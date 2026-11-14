use std::path::Path;

use bfm_service::backup::open_sink;
use bfm_service::config::{Config, StorageDriver};
use bfm_store::postgres::rename::{self, Found};
use bfm_store::schema::{DEFAULT_SCHEMA, OLD_SCHEMA};

use super::data::{MIN_FREE, check_space};
use crate::commands::backup::bundle;
use crate::pg_embedded::cluster::{self, NEW, Names, OLD};
use crate::pg_embedded::{Layout, Running, ensure_running};

pub const TMP_ROLE: &str = "bfm_upgrade";

pub struct Opts<'a> {
    pub home: &'a str,
    pub apply: bool,
    pub backup: bool,
    pub free: &'a dyn Fn(&Path) -> Option<u64>,
    pub now: f64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Nothing,
    Done,
    Rename,
    Refuse(String),
}

pub fn state(f: &Found) -> State {
    match (f.old_store, f.new_exists) {
        (false, false) => State::Nothing,
        (false, true) => State::Done,
        (true, false) => State::Rename,
        (true, true) => State::Refuse(format!(
            "schema {DEFAULT_SCHEMA} and schema {OLD_SCHEMA} both exist; refusing to touch either"
        )),
    }
}

fn err(e: impl std::fmt::Display) -> String {
    format!("db: {e}")
}

enum Dump<'a> {
    Url(&'a str),
    Run(&'a Running),
}

async fn backup(cfg: &Config, o: &Opts<'_>, url: &str, dump: Dump<'_>) -> Result<String, String> {
    if !o.backup {
        return Ok("db: backup skipped (--no-backup)".to_owned());
    }
    if let Some(sink) = open_sink(cfg).map_err(err)? {
        let m = bundle::create(cfg, o.home, &sink, o.now)
            .await
            .map_err(err)?;
        return Ok(format!(
            "db: snapshot {} taken with the backup tooling",
            m.id
        ));
    }
    let size = rename::query_strings(url, "select pg_database_size(current_database())::text")
        .await
        .map_err(err)?
        .first()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let dir = Path::new(&cfg.data_dir).join("upgrade-backup");
    std::fs::create_dir_all(&dir).map_err(|e| err(format!("{}: {e}", dir.display())))?;
    check_space(&cfg.data_dir, size + MIN_FREE, o.free).map_err(err)?;
    let out = dir.join(format!("pre-bfm-{}.dump", o.now as u64));
    match dump {
        Dump::Url(u) => bundle::dump_url(u, &out).await,
        Dump::Run(r) => r.dump(&out).await,
    }
    .map_err(err)?;
    Ok(format!(
        "db: dump written to {} (restore with pg_restore)",
        out.display()
    ))
}

async fn matches_counts(url: &str, before: &[String], after_schema: &str) -> Result<(), String> {
    let after = rename::counts(url, after_schema).await.map_err(err)?;
    if before == after.as_slice() {
        return Ok(());
    }
    Err(err(format!(
        "row counts differ after the rename\nbefore: {before:?}\nafter: {after:?}"
    )))
}

async fn external(cfg: &Config, url: &str, o: &Opts<'_>) -> Result<Vec<String>, String> {
    let found = rename::inspect(url).await.map_err(err)?;
    match state(&found) {
        State::Nothing => return Ok(vec!["db: no BFM store in this database yet".to_owned()]),
        State::Done => {
            return Ok(vec![format!(
                "db: schema {DEFAULT_SCHEMA} is already in place, nothing to do"
            )]);
        }
        State::Refuse(e) => return Err(err(e)),
        State::Rename => {}
    }
    let mut out = vec![
        format!(
            "db: external PostgreSQL: rename schema {OLD_SCHEMA} to {DEFAULT_SCHEMA} in one transaction; the database and role names belong to your server and stay as they are"
        ),
        format!(
            "db: undo with: {}",
            rename::schema_inverse().to_owned() + ";"
        ),
    ];
    if !o.apply {
        return Ok(out);
    }
    let before = rename::counts(url, OLD_SCHEMA).await.map_err(err)?;
    out.push(backup(cfg, o, url, Dump::Url(url)).await?);
    rename::rename_schema(url).await.map_err(err)?;
    matches_counts(url, &before, DEFAULT_SCHEMA).await?;
    out.push(format!(
        "db: renamed schema {OLD_SCHEMA} to {DEFAULT_SCHEMA}"
    ));
    Ok(out)
}

fn admin(sock: &Path, user: &'static str) -> String {
    cluster::dsn(
        sock,
        &Names {
            user,
            db: "postgres",
        },
    )
}

async fn pair(url: &str, sql: &str) -> Result<Vec<String>, String> {
    rename::query_strings(url, sql).await.map_err(err)
}

async fn embedded_with(
    cfg: &Config,
    o: &Opts<'_>,
    l: &Layout,
    run: &Running,
) -> Result<Vec<String>, String> {
    let sock = cluster::pid_socket(&l.data())
        .ok_or_else(|| err("the embedded cluster has no socket directory"))?;
    let names = run.names;
    let adm = admin(&sock, names.user);
    if o.apply {
        let _ = rename::execute(&adm, &format!("drop role if exists {TMP_ROLE}")).await;
    }
    let found = rename::inspect(&run.dsn).await.map_err(err)?;
    let dbs = pair(
        &adm,
        "select datname from pg_database where datname in ('bfm', 'memory')",
    )
    .await?;
    let roles = pair(
        &adm,
        "select rolname from pg_roles where rolname in ('bfm', 'memory')",
    )
    .await?;
    if dbs.len() > 1 || roles.len() > 1 {
        return Err(err(
            "both a bfm and a memory database or role exist; refusing to touch either",
        ));
    }
    let schema = state(&found);
    if let State::Refuse(e) = &schema {
        return Err(err(e));
    }
    let (rename_schema, rename_db, rename_role) = (
        schema == State::Rename,
        names.db == OLD.db,
        names.user == OLD.user,
    );
    if !(rename_schema || rename_db || rename_role) {
        return Ok(vec![
            "db: embedded names are already bfm, nothing to do".to_owned(),
        ]);
    }
    let mut out = vec![format!(
        "db: embedded PostgreSQL: rename{}{}{} from memory to bfm while the server is down",
        if rename_role { " role," } else { "" },
        if rename_db { " database," } else { "" },
        if rename_schema { " schema" } else { "" }
    )];
    out.push(format!(
        "db: undo, before moving the data dir back and with the server stopped: in database postgres as role {nu}: create role {TMP_ROLE} superuser login; then as {TMP_ROLE}: alter database \"{}\" rename to \"{}\"; alter role \"{nu}\" rename to \"{}\"; then in database {}: {}; then drop role {TMP_ROLE}",
        NEW.db, OLD.db, OLD.user, OLD.db, rename::schema_inverse(),
        nu = NEW.user
    ));
    if !o.apply {
        return Ok(out);
    }
    let cur = if rename_schema {
        OLD_SCHEMA
    } else {
        DEFAULT_SCHEMA
    };
    let before = rename::counts(&run.dsn, cur).await.map_err(err)?;
    out.push(backup(cfg, o, &run.dsn, Dump::Run(run)).await?);
    if rename_schema {
        rename::rename_schema(&run.dsn).await.map_err(err)?;
    }
    let fin = Names {
        user: if rename_role { NEW.user } else { names.user },
        db: if rename_db { NEW.db } else { names.db },
    };
    if rename_db || rename_role {
        let tmp = admin_tmp(&sock);
        let mut stmts = Vec::new();
        if rename_db {
            stmts.push(format!("alter database {} rename to {}", OLD.db, NEW.db));
        }
        if rename_role {
            stmts.push(format!("alter role {} rename to {}", OLD.user, NEW.user));
        }
        let res = async {
            rename::execute(&adm, &format!("drop role if exists {TMP_ROLE}"))
                .await
                .map_err(err)?;
            rename::execute(&adm, &format!("create role {TMP_ROLE} superuser login"))
                .await
                .map_err(err)?;
            rename::execute_in_tx(&tmp, &stmts).await.map_err(err)
        }
        .await;
        let _ = rename::execute(
            &admin(&sock, fin.user),
            &format!("drop role if exists {TMP_ROLE}"),
        )
        .await;
        if let Err(e) = res {
            if rename_schema {
                let _ = rename::execute(&run.dsn, &rename::schema_inverse()).await;
            }
            return Err(format!(
                "{e}; nothing was renamed{}",
                if rename_schema {
                    " (the schema rename was undone)"
                } else {
                    ""
                }
            ));
        }
    }
    matches_counts(&cluster::dsn(&sock, &fin), &before, DEFAULT_SCHEMA).await?;
    out.push(format!(
        "db: embedded PostgreSQL now uses role {}, database {} and schema {DEFAULT_SCHEMA}",
        fin.user, fin.db
    ));
    Ok(out)
}

fn admin_tmp(sock: &Path) -> String {
    let host: String =
        form_urlencoded::byte_serialize(sock.as_os_str().as_encoded_bytes()).collect();
    format!(
        "postgresql://{TMP_ROLE}@/postgres?host={host}&port={}&sslmode=disable",
        cluster::PORT
    )
}

async fn embedded(cfg: &Config, o: &Opts<'_>) -> Result<Vec<String>, String> {
    let l = Layout::at(o.home, &cfg.data_dir);
    if !l.data().join("PG_VERSION").is_file() {
        return Ok(vec![format!(
            "db: no embedded cluster in {}, nothing to do",
            l.cluster.display()
        )]);
    }
    let inst = crate::pg_embedded::read_install(&l)?;
    let up = match &inst {
        Some(i) => cluster::running(&l.dist(&i.pg, &i.target), &l.data()).await,
        None => false,
    };
    if !o.apply && !up {
        return Ok(vec![
            "db: embedded PostgreSQL is stopped: when applied, it is started, its role, database and schema memory are renamed to bfm in one transaction each, and it is stopped again"
                .to_owned(),
        ]);
    }
    let mut orphan = None;
    if o.apply
        && up
        && let Some(i) = &inst
    {
        let stop = cluster::stop(&l.dist(&i.pg, &i.target), &l.data()).await;
        orphan = Some(match stop {
            Ok(()) => format!(
                "db: stopped an embedded PostgreSQL left running on {}",
                l.data().display()
            ),
            Err(e) => {
                return Err(err(format!(
                    "an embedded PostgreSQL is still running on {} and did not stop: {e}; stop it with: pg_ctl -D {} -m fast stop",
                    l.data().display(),
                    l.data().display()
                )));
            }
        });
    }
    let run = ensure_running(&l).await?;
    let res = embedded_with(cfg, o, &l, &run).await;
    if let Err(e) = run.stop_if_started().await {
        return res.and_then(|_| Err(err(format!("could not stop the embedded cluster: {e}"))));
    }
    res.map(|mut lines| {
        lines.splice(0..0, orphan);
        lines
    })
}

pub async fn run(cfg: &Config, o: &Opts<'_>) -> Result<Vec<String>, String> {
    match cfg.storage_driver {
        StorageDriver::Sqlite => Ok(vec!["db: sqlite store, no change".to_owned()]),
        StorageDriver::Postgres => {
            let url = cfg
                .database_url
                .as_deref()
                .ok_or_else(|| err("database_url is required for postgres storage"))?;
            external(cfg, url, o).await
        }
        StorageDriver::PostgresEmbedded => embedded(cfg, o).await,
    }
}

#[cfg(test)]
mod tests {
    use bfm_core::js_json::JsonValue;
    use bfm_service::config::parse_config;
    use bfm_store::postgres::{PostgresOptions, open_postgres_storage};

    use super::*;
    use crate::commands::upgrade::data::free_bytes;
    use crate::pg_embedded::{Install, write_install};

    fn tmp() -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("bfm-up-db-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&p).unwrap_or_else(|e| panic!("{e}"));
        p
    }

    fn cfg(driver: &str, url: Option<&str>, dir: &Path) -> Config {
        let mut o = vec![
            ("storage_driver", driver.to_owned()),
            ("embedding_api_key", "sk".to_owned()),
            ("data_dir", dir.to_string_lossy().into_owned()),
        ];
        if let Some(u) = url {
            o.push(("database_url", u.to_owned()));
        }
        let raw = JsonValue::Object(
            o.into_iter()
                .map(|(k, v)| (k.to_owned(), JsonValue::String(v)))
                .collect(),
        );
        parse_config(&raw, &bfm_core::compat::Env::new(), "/h")
            .unwrap_or_else(|e| panic!("{}", e.text()))
    }

    fn opts_in(home: &str, apply: bool, backup: bool) -> Opts<'_> {
        Opts {
            home,
            apply,
            backup,
            free: &free_bytes,
            now: 1_700_000_000_000.0,
        }
    }

    fn opts(apply: bool, backup: bool) -> Opts<'static> {
        opts_in("/h", apply, backup)
    }

    const ROWS: [&str; 3] = [
        "insert into {s}.memories(id, namespace, frontmatter, content) values ('m1', 'default', '{\"id\":\"m1\",\"namespace\":\"default\"}', 'one'), ('m2', 'default', '{\"id\":\"m2\",\"namespace\":\"default\"}', 'two')",
        "insert into {s}.documents(key, body) values ('k1', convert_to('x', 'UTF8'))",
        "insert into {s}.stream_entries(key, body) values ('s1', convert_to('y', 'UTF8'))",
    ];

    async fn seed(url: &str, schema: &str) {
        let store = open_postgres_storage(PostgresOptions {
            url: url.to_owned(),
            schema: Some(schema.to_owned()),
            cache: None,
            pool_max: None,
        })
        .await
        .unwrap_or_else(|e| panic!("{e}"));
        store.close().await.unwrap_or_else(|e| panic!("{e}"));
        for r in ROWS {
            rename::execute(url, &r.replace("{s}", schema))
                .await
                .unwrap_or_else(|e| panic!("{e}"));
        }
    }

    async fn reopen(url: &str) {
        let store = open_postgres_storage(PostgresOptions {
            url: url.to_owned(),
            schema: None,
            cache: None,
            pool_max: None,
        })
        .await
        .unwrap_or_else(|e| panic!("{e}"));
        store.close().await.unwrap_or_else(|e| panic!("{e}"));
    }

    fn row(counts: &[String], table: &str) -> Option<String> {
        counts.iter().find(|c| c.starts_with(table)).cloned()
    }

    #[test]
    fn the_schema_states_decide_rename_done_nothing_or_refuse() {
        let f = |old_store, new_exists| Found {
            old_store,
            new_exists,
            new_store: new_exists,
        };
        assert_eq!(state(&f(true, false)), State::Rename);
        assert_eq!(state(&f(false, true)), State::Done);
        assert_eq!(state(&f(false, false)), State::Nothing);
        assert!(matches!(state(&f(true, true)), State::Refuse(_)));
    }

    #[tokio::test]
    async fn the_pre_upgrade_dump_is_a_real_file() {
        let Some(base) = bfm_core::compat::env_var("BFM_TEST_DATABASE_URL") else {
            eprintln!("dump test skipped: BFM_TEST_DATABASE_URL is unset");
            return;
        };
        let name = format!("bfm_dump_{}", uuid::Uuid::new_v4().simple());
        rename::execute(&base, &format!("create database {name}"))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let url = format!(
            "{}/{name}",
            base.rsplit_once('/').map_or(base.as_str(), |x| x.0)
        );
        seed(&url, "memory").await;
        let dir = tmp();
        let out = dir.join("pre.dump");
        bundle::dump_url(&url, &out)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let len = std::fs::metadata(&out).map_or(0, |m| m.len());
        assert!(len > 0, "the dump is empty");
        rename::execute(&base, &format!("drop database {name} with (force)"))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn an_external_store_gets_only_its_schema_renamed_once() {
        let Some(base) = bfm_core::compat::env_var("BFM_TEST_DATABASE_URL") else {
            eprintln!("external rename test skipped: BFM_TEST_DATABASE_URL is unset");
            return;
        };
        let name = format!("bfm_up_{}", uuid::Uuid::new_v4().simple());
        rename::execute(&base, &format!("create database {name}"))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let url = format!(
            "{}/{name}",
            base.rsplit_once('/').map_or(base.as_str(), |x| x.0)
        );
        seed(&url, "memory").await;
        reopen(&url).await;
        let found = rename::inspect(&url)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(
            found.old_store && !found.new_exists,
            "an old store opens untouched"
        );
        let before = rename::counts(&url, "memory")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(row(&before, "memories").as_deref(), Some("memories=2"));
        let dir = tmp();
        let c = cfg("postgres", Some(&url), &dir);
        let dry = run(&c, &opts(false, false))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(dry[0].contains("external PostgreSQL") && dry[1].contains("rename to \"memory\""));
        assert!(rename::inspect(&url).await.is_ok_and(|f| f.old_store));
        let out = run(&c, &opts(true, false))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(
            out.iter()
                .any(|l| l.contains("renamed schema memory to bfm")),
            "{out:?}"
        );
        let after = rename::counts(&url, "bfm")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(before, after);
        reopen(&url).await;
        let found = rename::inspect(&url)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(
            !found.old_store && found.new_store,
            "reopening made no second schema"
        );
        let again = run(&c, &opts(true, false))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(again[0].contains("already in place"), "{again:?}");
        rename::execute(&url, "create schema memory")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        seed(&url, "memory").await;
        let refused = run(&c, &opts(true, false)).await;
        assert!(refused.is_err_and(|e| e.contains("both exist")));
        rename::execute(&base, &format!("drop database {name} with (force)"))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn dist() -> Option<std::path::PathBuf> {
        let p = std::env::var("BFM_TEST_PG_DIST")
            .unwrap_or_else(|_| "/opt/homebrew/opt/postgresql@18".to_owned());
        let p = std::path::PathBuf::from(p);
        p.join("bin").join("postgres").exists().then_some(p)
    }

    #[tokio::test]
    async fn an_embedded_cluster_moves_role_database_and_schema_and_can_be_undone() {
        let Some(brew) = dist() else {
            eprintln!("embedded rename test skipped: no PostgreSQL 18 binaries");
            return;
        };
        let home = tmp();
        let hs = home.to_string_lossy().into_owned();
        let data_dir = home.join("data");
        let c = cfg("postgres-embedded", None, &data_dir);
        let l = Layout::at(&hs, &c.data_dir);
        crate::pg_embedded::private_dir(&l.root).unwrap_or_else(|e| panic!("{e}"));
        let d = l.dist("18.6", "test");
        std::fs::create_dir_all(d.parent().unwrap_or(&l.root)).unwrap_or_else(|e| panic!("{e}"));
        std::os::unix::fs::symlink(&brew, &d).unwrap_or_else(|e| panic!("{e}"));
        write_install(
            &l,
            &Install {
                pg: "18.6".to_owned(),
                target: "test".to_owned(),
                sha256: "x".to_owned(),
            },
        )
        .unwrap_or_else(|e| panic!("{e}"));
        crate::pg_embedded::private_dir(&l.cluster).unwrap_or_else(|e| panic!("{e}"));
        cluster::initdb(&d, &l.data(), OLD.user, &[])
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let sock = l.socket_dir().unwrap_or_else(|e| panic!("{e}"));
        cluster::start(&d, &l.data(), &l.log(), &sock)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        cluster::psql(&d, &sock, OLD.user, "postgres", "create database memory")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let old_url = cluster::dsn(&sock, &OLD);
        seed(&old_url, "memory").await;
        cluster::stop(&d, &l.data())
            .await
            .unwrap_or_else(|e| panic!("{e}"));

        let run = ensure_running(&l).await.unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(run.names, OLD, "an old cluster is recognised by its names");
        reopen(&run.dsn).await;
        let sock = cluster::pid_socket(&l.data()).unwrap_or_else(|| panic!("no socket"));
        rename::execute(&admin(&sock, OLD.user), "create database bfm")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        run.stop_if_started()
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let refused = super::run(&c, &opts_in(&hs, true, false)).await;
        assert!(
            refused
                .as_ref()
                .is_err_and(|e| e.contains("both a bfm and a memory")),
            "{refused:?}"
        );
        let run = ensure_running(&l).await.unwrap_or_else(|e| panic!("{e}"));
        let sock = cluster::pid_socket(&l.data()).unwrap_or_else(|| panic!("no socket"));
        rename::execute(&admin(&sock, OLD.user), "drop database bfm")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        run.stop_if_started()
            .await
            .unwrap_or_else(|e| panic!("{e}"));

        let dry = super::run(&c, &opts_in(&hs, false, true))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(dry[0].contains("stopped"), "{dry:?}");
        let orphan = ensure_running(&l).await.unwrap_or_else(|e| panic!("{e}"));
        assert!(orphan.started && cluster::running(&d, &l.data()).await);
        let out = super::run(&c, &opts_in(&hs, true, true))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(out[0].contains("left running"), "{out:?}");
        assert!(!cluster::running(&d, &l.data()).await);
        assert!(out.iter().any(|l| l.contains("dump written")), "{out:?}");
        assert!(
            out.iter()
                .any(|l| l.contains("role bfm, database bfm and schema bfm")),
            "{out:?}"
        );
        let dumps = std::fs::read_dir(data_dir.join("upgrade-backup"))
            .map(|d| d.count())
            .unwrap_or(0);
        assert_eq!(dumps, 1);

        let run = ensure_running(&l).await.unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(run.names, NEW);
        reopen(&run.dsn).await;
        let found = rename::inspect(&run.dsn)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(!found.old_store && found.new_store);
        let counts = rename::counts(&run.dsn, "bfm")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(row(&counts, "memories").as_deref(), Some("memories=2"));
        assert_eq!(row(&counts, "documents").as_deref(), Some("documents=2"));
        assert_eq!(
            row(&counts, "stream_entries").as_deref(),
            Some("stream_entries=1")
        );
        let roles = rename::query_strings(
            &admin(&cluster::pid_socket(&l.data()).unwrap_or_else(|| panic!("no socket")), NEW.user),
            "select rolname from pg_roles where rolname in ('memory', 'bfm', 'bfm_upgrade') order by 1",
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(roles, vec!["bfm".to_owned()], "the helper role is gone");
        run.stop_if_started()
            .await
            .unwrap_or_else(|e| panic!("{e}"));

        let again = super::run(&c, &opts_in(&hs, true, false))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(again[0].contains("already bfm"), "{again:?}");

        let run = ensure_running(&l).await.unwrap_or_else(|e| panic!("{e}"));
        let sock = cluster::pid_socket(&l.data()).unwrap_or_else(|| panic!("no socket"));
        let (adm, tmp_adm) = (admin(&sock, NEW.user), admin_tmp(&sock));
        rename::execute(&adm, &format!("create role {TMP_ROLE} superuser login"))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        rename::execute_in_tx(
            &tmp_adm,
            &[
                format!("alter database {} rename to {}", NEW.db, OLD.db),
                format!("alter role {} rename to {}", NEW.user, OLD.user),
            ],
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
        rename::execute(&admin(&sock, OLD.user), &format!("drop role {TMP_ROLE}"))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        rename::execute(&cluster::dsn(&sock, &OLD), &rename::schema_inverse())
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        run.stop_if_started()
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let back = ensure_running(&l).await.unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(back.names, OLD);
        reopen(&back.dsn).await;
        back.stop_if_started()
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let _ = std::fs::remove_dir_all(&home);
    }
}
