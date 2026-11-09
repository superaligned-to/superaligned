use memory_service::extraction::ExtractOptions;

pub const DEFAULT_ARM: &str = "baseline";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Runnable,
    NotBuilt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Arm {
    pub name: &'static str,
    pub status: Status,
}

pub const ARMS: [Arm; 7] = [
    Arm {
        name: DEFAULT_ARM,
        status: Status::Runnable,
    },
    Arm {
        name: "coding-instructions",
        status: Status::NotBuilt,
    },
    Arm {
        name: "coding-vocabulary",
        status: Status::NotBuilt,
    },
    Arm {
        name: "coding-edges",
        status: Status::NotBuilt,
    },
    Arm {
        name: "coding-judge",
        status: Status::NotBuilt,
    },
    Arm {
        name: "tool-loop-chat",
        status: Status::NotBuilt,
    },
    Arm {
        name: "tool-loop-codex",
        status: Status::NotBuilt,
    },
];

pub fn find(name: &str) -> Option<Arm> {
    ARMS.iter().find(|a| a.name == name).copied()
}

pub fn options_for(arm: &Arm) -> Option<ExtractOptions> {
    match arm.status {
        Status::Runnable => Some(ExtractOptions::default()),
        Status::NotBuilt => None,
    }
}

pub fn pick(names: &[String]) -> Result<Vec<Arm>, String> {
    if names.is_empty() {
        return Ok(ARMS.to_vec());
    }

    names
        .iter()
        .map(|n| find(n).ok_or_else(|| format!("unknown arm {n:?}")))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_baseline_is_runnable_today() {
        let runnable: Vec<&str> = ARMS
            .iter()
            .filter(|a| a.status == Status::Runnable)
            .map(|a| a.name)
            .collect();

        assert_eq!(runnable, vec!["baseline"]);
    }

    #[test]
    fn the_arm_slots_for_the_other_tickets_are_named() {
        let names: Vec<&str> = ARMS.iter().map(|a| a.name).collect();

        assert_eq!(
            names,
            vec![
                "baseline",
                "coding-instructions",
                "coding-vocabulary",
                "coding-edges",
                "coding-judge",
                "tool-loop-chat",
                "tool-loop-codex",
            ]
        );
    }

    #[test]
    fn the_baseline_uses_the_default_extraction_text() {
        let opts = find(DEFAULT_ARM).and_then(|a| options_for(&a));

        assert_eq!(opts.map(|o| o.instruction), Some(None));
    }

    #[test]
    fn an_unbuilt_arm_has_no_extraction_call() {
        let arm = find("tool-loop-codex");

        assert!(arm.is_some());
        assert!(arm.and_then(|a| options_for(&a)).is_none());
    }

    #[test]
    fn picking_nothing_picks_every_arm_and_unknown_names_are_refused() {
        assert_eq!(pick(&[]).map(|a| a.len()), Ok(7));
        assert_eq!(pick(&["baseline".to_owned()]).map(|a| a.len()), Ok(1));
        assert!(pick(&["nope".to_owned()]).is_err());
    }
}
