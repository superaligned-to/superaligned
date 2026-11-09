pub const DEFAULT_ARM: &str = "baseline";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Runnable,
    NotBuilt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    Chat,
    Codex,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Default,
    Instructions,
    Vocabulary,
    Profile,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Json,
    Tools(Scope),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Arm {
    pub name: &'static str,
    pub status: Status,
    pub kind: Kind,
    pub needs: Option<Backend>,
}

pub const ARMS: [Arm; 7] = [
    Arm {
        name: DEFAULT_ARM,
        status: Status::Runnable,
        kind: Kind::Json,
        needs: None,
    },
    Arm {
        name: "tool-loop-chat",
        status: Status::Runnable,
        kind: Kind::Tools(Scope::Default),
        needs: Some(Backend::Chat),
    },
    Arm {
        name: "tool-loop-codex",
        status: Status::Runnable,
        kind: Kind::Tools(Scope::Default),
        needs: Some(Backend::Codex),
    },
    Arm {
        name: "coding-instructions",
        status: Status::Runnable,
        kind: Kind::Tools(Scope::Instructions),
        needs: None,
    },
    Arm {
        name: "coding-vocabulary",
        status: Status::Runnable,
        kind: Kind::Tools(Scope::Vocabulary),
        needs: None,
    },
    Arm {
        name: "coding-profile",
        status: Status::Runnable,
        kind: Kind::Tools(Scope::Profile),
        needs: None,
    },
    Arm {
        name: "coding-judge",
        status: Status::NotBuilt,
        kind: Kind::Tools(Scope::Profile),
        needs: None,
    },
];

pub fn find(name: &str) -> Option<Arm> {
    ARMS.iter().find(|a| a.name == name).copied()
}

pub fn supports(arm: &Arm, backend: Backend) -> bool {
    match (arm.kind, arm.needs) {
        (Kind::Json, _) => true,
        (Kind::Tools(_), Some(need)) => need == backend,
        (Kind::Tools(_), None) => backend != Backend::Other,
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

    fn names_where(f: impl Fn(&Arm) -> bool) -> Vec<&'static str> {
        ARMS.iter().filter(|a| f(a)).map(|a| a.name).collect()
    }

    #[test]
    fn every_arm_but_the_judge_is_runnable() {
        assert_eq!(
            names_where(|a| a.status == Status::Runnable),
            vec![
                "baseline",
                "tool-loop-chat",
                "tool-loop-codex",
                "coding-instructions",
                "coding-vocabulary",
                "coding-profile",
            ]
        );
        assert_eq!(
            names_where(|a| a.status == Status::NotBuilt),
            vec!["coding-judge"]
        );
    }

    #[test]
    fn the_baseline_is_the_json_path_and_the_others_use_tools() {
        assert_eq!(find(DEFAULT_ARM).map(|a| a.kind), Some(Kind::Json));
        assert!(
            ARMS.iter()
                .filter(|a| a.name != DEFAULT_ARM)
                .all(|a| matches!(a.kind, Kind::Tools(_)))
        );
    }

    #[test]
    fn the_coding_arms_add_a_larger_part_of_the_preset_each() {
        let scopes: Vec<Option<Scope>> =
            ["coding-instructions", "coding-vocabulary", "coding-profile"]
                .iter()
                .map(|n| match find(n).map(|a| a.kind) {
                    Some(Kind::Tools(s)) => Some(s),
                    _ => None,
                })
                .collect();

        assert_eq!(
            scopes,
            vec![
                Some(Scope::Instructions),
                Some(Scope::Vocabulary),
                Some(Scope::Profile)
            ]
        );
    }

    #[test]
    fn the_json_arm_runs_on_any_model_and_tool_arms_need_a_tool_backend() {
        let json = find(DEFAULT_ARM);
        let coding = find("coding-profile");
        let chat = find("tool-loop-chat");
        let codex = find("tool-loop-codex");

        for (arm, backend, want) in [
            (json, Backend::Other, true),
            (coding, Backend::Chat, true),
            (coding, Backend::Codex, true),
            (coding, Backend::Other, false),
            (chat, Backend::Chat, true),
            (chat, Backend::Codex, false),
            (codex, Backend::Codex, true),
            (codex, Backend::Chat, false),
        ] {
            assert_eq!(arm.map(|a| supports(&a, backend)), Some(want));
        }
    }

    #[test]
    fn picking_nothing_picks_every_arm_and_unknown_names_are_refused() {
        assert_eq!(pick(&[]).map(|a| a.len()), Ok(7));
        assert_eq!(pick(&["baseline".to_owned()]).map(|a| a.len()), Ok(1));
        assert!(pick(&["nope".to_owned()]).is_err());
    }
}
