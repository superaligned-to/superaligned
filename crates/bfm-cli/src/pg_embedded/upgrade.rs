use std::path::Path;

use super::pins::{Pin, major_of};
use super::{Install, Layout, cluster, dist, read_install, write_install};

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
            "the embedded cluster is PostgreSQL {from}, newer than the PostgreSQL {to} binaries; BFM cannot downgrade it"
        )),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Upgrade {
    pub old: Install,
    pub new: Install,
    pub from: u32,
    pub to: u32,
}

pub fn prepare(l: &Layout, want: &Pin) -> Result<Upgrade, String> {
    let old = read_install(l)?.ok_or_else(super::not_installed)?;
    let (from, to) = match plan(l.data_version().as_deref(), want.version) {
        Plan::Major { from, to } => (from, to),
        Plan::Fresh => return Err("there is no embedded cluster to upgrade".to_owned()),
        Plan::Same => {
            return Err(format!(
                "the embedded cluster is already PostgreSQL {}",
                want.major()
            ));
        }
        Plan::Refuse(e) => return Err(e),
    };
    if major_of(&old.pg) != Some(from) {
        return Err(format!(
            "the cluster is PostgreSQL {from} but install.json names {}; the PostgreSQL {from} binaries pg_upgrade needs are missing",
            old.pg
        ));
    }
    if !dist::installed(&l.dist(&old.pg, &old.target)) {
        return Err(format!(
            "the PostgreSQL {} binaries are missing from {}; pg_upgrade needs them",
            old.pg,
            l.dist(&old.pg, &old.target).display()
        ));
    }
    Ok(Upgrade {
        old,
        new: Install::of(want),
        from,
        to,
    })
}

pub async fn run(l: &Layout, u: &Upgrade, stamp: &str) -> Result<Vec<String>, String> {
    let old = l.dist(&u.old.pg, &u.old.target);
    let new = l.dist(&u.new.pg, &u.new.target);
    if !dist::installed(&new) || !cluster::bin(&new, "pg_upgrade").is_file() {
        return Err(format!(
            "the PostgreSQL {} binaries are not installed",
            u.new.pg
        ));
    }
    let data = l.data();
    if cluster::running(&old, &data).await {
        return Err("the embedded cluster is running; stop `bfm serve` first".to_owned());
    }
    let addr = l.addr()?;
    let next = l.cluster.join("data.next");
    if next.exists() {
        std::fs::remove_dir_all(&next).map_err(|e| format!("{}: {e}", next.display()))?;
    }

    cluster::start(&old, &data, &l.log(), &addr).await?;
    let before = cluster::fingerprint(&old, &addr, &cluster::NEW).await;
    cluster::stop(&old, &data).await?;
    let before = before?;

    let sums = cluster::checksums(&old, &data).await?;
    let flag = if sums {
        "--data-checksums"
    } else {
        "--no-data-checksums"
    };
    let res = migrate(
        l,
        &old,
        &new,
        &next,
        &addr,
        flag,
        &(before.clone(), cluster::NEW),
    )
    .await;
    let _ = std::fs::remove_file(l.cluster.join("delete_old_cluster.sh"));
    if let Err(e) = res {
        let _ = std::fs::remove_dir_all(&next);
        return Err(format!(
            "{e}\nthe PostgreSQL {} cluster in {} is untouched",
            u.from,
            data.display()
        ));
    }

    let backup = l.cluster.join(format!("data.pg{}-{stamp}", u.from));
    std::fs::rename(&data, &backup).map_err(|e| format!("{}: {e}", backup.display()))?;
    if let Err(e) = std::fs::rename(&next, &data) {
        let back = std::fs::rename(&backup, &data).map_or_else(
            |b| format!("restoring {} failed too ({b})", backup.display()),
            |()| format!("the PostgreSQL {} cluster is back in place", u.from),
        );
        return Err(format!(
            "{} -> {}: {e}; {back}; the upgraded cluster is in {}",
            next.display(),
            data.display(),
            next.display()
        ));
    }
    write_install(l, &u.new)?;
    Ok(vec![
        format!(
            "upgraded the embedded cluster from PostgreSQL {} to {}",
            u.old.pg, u.new.pg
        ),
        format!("verified {} table row counts", before.lines().count()),
        format!(
            "the PostgreSQL {} cluster is kept in {} and its binaries in {}; remove them once you are satisfied",
            u.from,
            backup.display(),
            old.display()
        ),
    ])
}

async fn migrate(
    l: &Layout,
    old: &Path,
    new: &Path,
    next: &Path,
    addr: &cluster::Addr,
    flag: &str,
    seen: &(String, cluster::Names),
) -> Result<(), String> {
    let (before, names) = (seen.0.as_str(), &seen.1);
    cluster::initdb(new, next, names.user, l.init_auth()?.as_deref(), &[flag]).await?;
    let upgrade = |check: bool| {
        let mut c = cluster::tool(new, "pg_upgrade");
        c.current_dir(&l.cluster)
            .arg("-b")
            .arg(old.join("bin"))
            .arg("-B")
            .arg(new.join("bin"))
            .arg("-d")
            .arg(l.data())
            .arg("-D")
            .arg(next)
            .args(["-U", names.user]);
        match addr {
            cluster::Addr::Socket(sock) => c.arg("-s").arg(sock),
            cluster::Addr::Tcp { password, .. } => c.env("PGPASSWORD", password),
        };
        if check {
            c.arg("--check");
        }
        c
    };
    cluster::exec(&mut upgrade(true))
        .await
        .map_err(|e| format!("pg_upgrade --check refused: {e}"))?;
    cluster::exec(&mut upgrade(false))
        .await
        .map_err(|e| format!("pg_upgrade failed: {e}"))?;
    cluster::start(new, next, &l.log(), addr).await?;
    let after = cluster::fingerprint(new, addr, names).await;
    cluster::stop(new, next).await?;
    let after = after?;
    if after != before {
        return Err(format!(
            "verification failed: row counts differ after pg_upgrade\nbefore:\n{before}\nafter:\n{after}"
        ));
    }
    Ok(())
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

    fn layout(tag: &str) -> Layout {
        let root = std::env::temp_dir().join(format!("nm-up-{tag}-{}", uuid::Uuid::new_v4()));
        let l = Layout {
            cluster: root.join("data-dir").join("postgres"),
            root,
        };
        let _ = std::fs::create_dir_all(l.data());
        l
    }

    fn fake_dist(l: &Layout, version: &str) {
        let dist = l.dist(version, "t");
        let _ = std::fs::create_dir_all(dist.join("bin"));
        for b in ["postgres", "initdb", "pg_ctl", "psql", "pg_upgrade"] {
            let _ = std::fs::write(cluster::bin(&dist, b), "");
        }
    }

    const P19: Pin = Pin {
        version: "19.0.1",
        target: "t",
        sha256: "",
        size: 0,
    };

    #[test]
    fn prepare_needs_the_old_major_binaries_side_by_side() {
        let l = layout("prep");
        assert!(
            prepare(&l, &P19)
                .err()
                .unwrap_or_default()
                .contains("not installed")
        );
        let old = Install {
            pg: "18.6.1".to_owned(),
            target: "t".to_owned(),
            sha256: "x".to_owned(),
        };
        let _ = write_install(&l, &old);
        assert!(
            prepare(&l, &P19)
                .err()
                .unwrap_or_default()
                .contains("no embedded cluster")
        );
        let _ = std::fs::write(l.data().join("PG_VERSION"), "19\n");
        assert!(
            prepare(&l, &P19)
                .err()
                .unwrap_or_default()
                .contains("already")
        );
        let _ = std::fs::write(l.data().join("PG_VERSION"), "17\n");
        assert!(
            prepare(&l, &P19)
                .err()
                .unwrap_or_default()
                .contains("binaries pg_upgrade needs are missing")
        );
        let _ = std::fs::write(l.data().join("PG_VERSION"), "18\n");
        assert!(
            prepare(&l, &P19)
                .err()
                .unwrap_or_default()
                .contains("are missing from")
        );
        fake_dist(&l, "18.6.1");
        assert_eq!(
            prepare(&l, &P19),
            Ok(Upgrade {
                old,
                new: Install::of(&P19),
                from: 18,
                to: 19
            })
        );
        let _ = std::fs::remove_dir_all(&l.root);
    }
}
