use super::pins::major_of;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plan {
    Fresh,
    Same,
    Major { from: u32, to: u32 },
    Refuse(String),
}

#[must_use]
pub fn plan(data_version: Option<&str>, binaries: &str) -> Plan {
    let Some(to) = major_of(binaries) else {
        return Plan::Refuse(format!("unrecognised PostgreSQL version {binaries:?}"));
    };
    let Some(v) = data_version else {
        return Plan::Fresh;
    };
    match major_of(v) {
        None => Plan::Refuse(format!("unrecognised PG_VERSION {:?}", v.trim())),
        Some(from) if from == to => Plan::Same,
        Some(from) if from < to => Plan::Major { from, to },
        Some(from) => Plan::Refuse(format!(
            "the local cluster is PostgreSQL {from}, newer than the PostgreSQL {to} binaries; Superaligned cannot downgrade it"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_plan_compares_the_data_major_with_the_binaries() {
        assert_eq!(plan(None, "18.6.1"), Plan::Fresh);
        assert_eq!(plan(Some("18\n"), "18.6.1"), Plan::Same);
        assert_eq!(plan(Some("18\n"), "18.7.0"), Plan::Same);
        assert_eq!(
            plan(Some("17\n"), "18.6.1"),
            Plan::Major { from: 17, to: 18 }
        );
        assert!(
            matches!(plan(Some("19\n"), "18.6.1"), Plan::Refuse(e) if e.contains("cannot downgrade"))
        );
        assert!(
            matches!(plan(Some("garbage"), "18.6.1"), Plan::Refuse(e) if e.contains("PG_VERSION"))
        );
        assert!(matches!(plan(Some("18"), "x"), Plan::Refuse(_)));
    }
}
