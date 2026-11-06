use std::sync::Arc;

use tokio::sync::OnceCell;
use tokio_postgres::Row;

use memory_core::types::MemoryFile;

use crate::jobs::{Job, JobStatus, NewJob, now_ms};
use crate::port::StoreError;
use crate::postgres::{Backend, detached, store_error};

pub struct PgJobs {
    backend: Arc<Backend>,
    ready: OnceCell<()>,
}

const COLS: &str =
    "id,namespace,kind,key,payload::text,status,lease_until,lease,attempts,revision,created_at";

fn job_of(row: &Row) -> Job {
    let status: String = row.get(5);
    Job {
        id: row.get(0),
        namespace: row.get(1),
        kind: row.get(2),
        key: row.get(3),
        payload: row.get(4),
        status: match status.as_str() {
            "leased" => JobStatus::Leased,
            "failed" => JobStatus::Failed,
            _ => JobStatus::Queued,
        },
        lease_until: row.get(6),
        lease: row.get(7),
        attempts: row.get(8),
        revision: row.get(9),
        created_at: row.get(10),
    }
}

impl PgJobs {
    pub(crate) fn new(backend: Arc<Backend>) -> Self {
        Self {
            backend,
            ready: OnceCell::new(),
        }
    }

    pub(crate) async fn ensure(&self) -> Result<(), StoreError> {
        self.ready.get_or_try_init(|| detached(self.backend.transaction_result(|| async {
            let c = self.backend.active_client()?;
            let key = format!("memory:jobs:{}", self.backend.schema());
            c.query(crate::schema::ADVISORY_XACT_LOCK, &[&key]).await.map_err(store_error)?;
            c.batch_execute("create table if not exists janitor_jobs (
                id text primary key, namespace text not null, kind text not null, key text not null,
                payload jsonb not null, status text not null check(status in ('queued','leased','failed')),
                lease_until bigint not null default 0, lease text not null default '',
                attempts integer not null default 0, revision bigint not null default 1,
                created_at bigint not null, unique(namespace,kind,key));
                create index if not exists janitor_jobs_claim on janitor_jobs(namespace,status,lease_until);
                create table if not exists janitor_watermarks(namespace text primary key, stamp text not null);
                create index if not exists memories_entity_normalized on memories(namespace,(lower(btrim(frontmatter->>'entityRef'))));
                create index if not exists memories_supersession_bucket on memories(namespace,(lower(btrim(frontmatter->>'entityRef'))),(frontmatter->'structuredAttributes'));
"
            ).await.map_err(store_error)?;
            // Schemas created before the rename carry the trigger and function under
            // the project's former name; replace them so only one trigger enqueues.
            c.batch_execute("drop trigger if exists nevermem_dirty on memories;
                drop function if exists nevermem_enqueue_dirty();").await.map_err(store_error)?;
            c.batch_execute(r#"create or replace function memory_enqueue_dirty() returns trigger language plpgsql as $$
                declare m memories%rowtype; names text[]; name text; payload jsonb; stamp bigint;
                begin
                    if TG_OP='UPDATE' and NEW.namespace=OLD.namespace and NEW.content=OLD.content and
                        (NEW.frontmatter-'accessCount'-'lastAccessed'-'recurrence') =
                        (OLD.frontmatter-'accessCount'-'lastAccessed'-'recurrence') then return NEW; end if;
                    if TG_OP='DELETE' then m:=OLD; else m:=NEW; end if;
                    if jsonb_typeof(m.frontmatter->'derivedFrom') in ('array','string') and
                        coalesce(m.frontmatter->>'derivedFrom','') not in ('','[]') then
                        if TG_OP='DELETE' then return OLD; else return NEW; end if;
                    end if;
                    stamp := (extract(epoch from clock_timestamp())*1000)::bigint;
                    if TG_OP='UPDATE' then
                        if OLD.namespace<>NEW.namespace then
                            payload := jsonb_build_object('version',OLD.version::text,'deleted',true);
                            insert into janitor_jobs(id,namespace,kind,key,payload,status,created_at)
                                values(gen_random_uuid()::text,OLD.namespace,'memory',OLD.id,payload,'queued',stamp)
                                on conflict(namespace,kind,key) do update set payload=excluded.payload,
                                revision=janitor_jobs.revision+1,attempts=0,
                                status=case when janitor_jobs.status='leased' then 'leased' else 'queued' end;
                            name := OLD.frontmatter->>'entityRef';
                            if name is not null and btrim(name)<>'' then
                                payload := jsonb_build_object('name',name,'version',OLD.version::text,'memory',OLD.id,'deleted',true);
                                insert into janitor_jobs(id,namespace,kind,key,payload,status,created_at)
                                    values(gen_random_uuid()::text,OLD.namespace,'entity',lower(btrim(name)),payload,'queued',stamp)
                                    on conflict(namespace,kind,key) do update set payload=excluded.payload,
                                    revision=janitor_jobs.revision+1,attempts=0,
                                    status=case when janitor_jobs.status='leased' then 'leased' else 'queued' end;
                            end if;
                        end if;
                    end if;
                    payload := jsonb_build_object('version',m.version::text,'deleted',TG_OP='DELETE');
                    insert into janitor_jobs(id,namespace,kind,key,payload,status,created_at)
                        values(gen_random_uuid()::text,m.namespace,'memory',m.id,payload,'queued',stamp)
                        on conflict(namespace,kind,key) do update set payload=excluded.payload,
                        revision=janitor_jobs.revision+1,attempts=0,
                        status=case when janitor_jobs.status='leased' then 'leased' else 'queued' end;
                    names := array[m.frontmatter->>'entityRef'];
                    if TG_OP='UPDATE' and OLD.frontmatter->>'entityRef' is distinct from m.frontmatter->>'entityRef' then
                        names := array_append(names,OLD.frontmatter->>'entityRef');
                    end if;
                    foreach name in array names loop
                        if name is null or btrim(name)='' then continue; end if;
                        payload := jsonb_build_object('name',name,'version',m.version::text,'memory',m.id);
                        insert into janitor_jobs(id,namespace,kind,key,payload,status,created_at)
                            values(gen_random_uuid()::text,m.namespace,'entity',lower(btrim(name)),payload,'queued',stamp)
                            on conflict(namespace,kind,key) do update set payload=excluded.payload,
                            revision=janitor_jobs.revision+1,attempts=0,
                            status=case when janitor_jobs.status='leased' then 'leased' else 'queued' end;
                    end loop;
                    if TG_OP='DELETE' then return OLD; else return NEW; end if;
                end $$;
                drop trigger if exists memory_dirty on memories;
                create trigger memory_dirty after insert or update or delete on memories
                    for each row execute function memory_enqueue_dirty()"#).await.map_err(store_error)?;
            Ok(())
        }))).await?;
        Ok(())
    }

    pub async fn enqueue(&self, jobs: &[NewJob]) -> Result<usize, StoreError> {
        if jobs.is_empty() {
            return Ok(0);
        }
        self.ensure().await?;
        self.backend.transaction_result(|| async {
            let c = self.backend.active_client()?;
            let mut n = 0;
            for job in jobs {
                let id = uuid::Uuid::new_v4().to_string();
                n += c.execute("insert into janitor_jobs(id,namespace,kind,key,payload,status,created_at)
                    values($1,$2,$3,$4,$5::text::jsonb,'queued',$6)
                    on conflict(namespace,kind,key) do update set
                    payload=excluded.payload, revision=janitor_jobs.revision+1,
                    status=case when janitor_jobs.status='leased' then 'leased' else 'queued' end,
                    attempts=0
                    where janitor_jobs.payload != excluded.payload",
                    &[&id,&job.namespace,&job.kind,&job.key,&job.payload,&now_ms()]
                ).await.map_err(store_error)? as usize;
            }
            Ok(n)
        }).await
    }

    pub async fn claim(
        &self,
        ns: &str,
        kinds: &[&str],
        limit: usize,
        lease_ms: i64,
        max: i32,
    ) -> Result<Vec<Job>, StoreError> {
        self.ensure().await?;
        detached(self.backend.transaction_result(|| async {
            let c = self.backend.active_client()?;
            let now = now_ms();
            c.execute("update janitor_jobs set status='failed' where namespace=$1 and status='leased' and lease_until <= $2 and attempts >= $3",
                &[&ns,&now,&max]).await.map_err(store_error)?;
            let lease = uuid::Uuid::new_v4().to_string();
            let until = now.saturating_add(lease_ms);
            let limit = i64::try_from(limit).unwrap_or(i64::MAX);
            let rows = c.query(&format!("update janitor_jobs set status='leased',lease_until=$1,lease=$2,attempts=attempts+1
                where id in (select id from janitor_jobs where namespace=$3 and kind=any($4) and attempts<$5
                and (status='queued' or (status='leased' and lease_until<=$6))
                order by created_at,id for update skip locked limit $7) returning {COLS}"),
                &[&until,&lease,&ns,&kinds,&max,&now,&limit]).await.map_err(store_error)?;
            Ok(rows.iter().map(job_of).collect())
        })).await
    }

    pub async fn complete(&self, job: &Job) -> Result<bool, StoreError> {
        self.ensure().await?;
        self.backend.transaction_result(|| async {
            let c = self.backend.active_client()?;
            let deleted = c.execute("delete from janitor_jobs where id=$1 and lease=$2 and status='leased' and revision=$3",
                &[&job.id,&job.lease,&job.revision]).await.map_err(store_error)?;
            if deleted != 0 { return Ok(true); }
            let changed = c.execute("update janitor_jobs set status='queued',lease='',lease_until=0,attempts=0
                where id=$1 and lease=$2 and status='leased' and revision!=$3",
                &[&job.id,&job.lease,&job.revision]).await.map_err(store_error)?;
            Ok(changed != 0)
        }).await
    }

    pub async fn release(&self, job: &Job, max: i32) -> Result<(), StoreError> {
        self.ensure().await?;
        self.backend
            .work_client()
            .await?
            .client()
            .execute(
                "update janitor_jobs set
            status=case when revision=$3 and attempts >= $4 then 'failed' else 'queued' end,
            attempts=case when revision=$3 then attempts else 0 end,lease='',lease_until=0
            where id=$1 and lease=$2 and status='leased'",
                &[&job.id, &job.lease, &job.revision, &max],
            )
            .await
            .map_err(store_error)?;
        Ok(())
    }

    pub async fn renew(&self, job: &Job, lease_ms: i64) -> Result<bool, StoreError> {
        self.ensure().await?;
        let until = now_ms().saturating_add(lease_ms);
        let n = self
            .backend
            .work_client()
            .await?
            .client()
            .execute(
                "update janitor_jobs set lease_until=$3
            where id=$1 and lease=$2 and status='leased'",
                &[&job.id, &job.lease, &until],
            )
            .await
            .map_err(store_error)?;
        Ok(n != 0)
    }

    pub async fn defer(&self, job: &Job) -> Result<(), StoreError> {
        self.ensure().await?;
        self.backend
            .work_client()
            .await?
            .client()
            .execute(
                "update janitor_jobs set
            status='queued',attempts=greatest(attempts-1,0),lease='',lease_until=0
            where id=$1 and lease=$2 and status='leased'",
                &[&job.id, &job.lease],
            )
            .await
            .map_err(store_error)?;
        Ok(())
    }

    pub async fn count(&self, ns: &str) -> Result<usize, StoreError> {
        self.ensure().await?;
        let row = self
            .backend
            .work_client()
            .await?
            .client()
            .query_one(
                "select count(*) from janitor_jobs where namespace=$1 and status!='failed'",
                &[&ns],
            )
            .await
            .map_err(store_error)?;
        Ok(usize::try_from(row.get::<_, i64>(0)).unwrap_or(usize::MAX))
    }

    pub async fn watermark(&self, ns: &str) -> Result<Option<String>, StoreError> {
        self.ensure().await?;
        Ok(self
            .backend
            .work_client()
            .await?
            .client()
            .query_opt(
                "select stamp from janitor_watermarks where namespace=$1",
                &[&ns],
            )
            .await
            .map_err(store_error)?
            .map(|row| row.get(0)))
    }

    pub async fn set_watermark(&self, ns: &str, stamp: &str) -> Result<(), StoreError> {
        self.ensure().await?;
        self.backend.work_client().await?.client()
            .execute("insert into janitor_watermarks(namespace,stamp) values($1,$2)
                on conflict(namespace) do update set stamp=greatest(janitor_watermarks.stamp,excluded.stamp)",&[&ns,&stamp])
            .await.map_err(store_error)?;
        Ok(())
    }

    pub async fn dirty_memories(
        &self,
        ns: &str,
        since: &str,
    ) -> Result<Vec<MemoryFile>, StoreError> {
        let rows = self
            .backend
            .work_client()
            .await?
            .client()
            .query(
                "select id,namespace,frontmatter::text,content from memories where namespace=$1
                and coalesce(frontmatter->>'updated',frontmatter->>'created','') > $2",
                &[&ns, &since],
            )
            .await
            .map_err(store_error)?;
        rows.iter()
            .map(|row| self.backend.file_from_row(row))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn postgres_queue_claims_disjoint_leases_without_moving_schema_version() {
        let Ok(url) = std::env::var("MEMORY_TEST_DATABASE_URL") else {
            eprintln!("PostgreSQL job queue test skipped: MEMORY_TEST_DATABASE_URL is unset");
            return;
        };
        let schema = format!("test_jobs_{}", uuid::Uuid::new_v4().simple());
        let store = crate::postgres::open_postgres_storage(crate::postgres::PostgresOptions {
            url,
            schema: Some(schema.clone()),
            cache: None,
        })
        .await
        .unwrap_or_else(|e| panic!("{e}"));
        let pg = PgJobs::new(store.backend());
        let queue = Arc::new(AnyJobQueue::Postgres(pg));
        crate::jobs::tests::conformance(Arc::clone(&queue)).await;
        use crate::port::StorageLike;
        use memory_core::types::{MemoryCategory, MemoryFrontmatter, MemoryWrite};
        let storage = store.storage();
        let mut fm = MemoryFrontmatter::new(
            "trigger-memory",
            MemoryCategory::Fact,
            "2000-01-01T00:00:00.000Z",
            "2000-01-01T00:00:00.000Z",
            "fixture",
            "trigger",
        );
        fm.set(
            "entityRef",
            memory_core::js_json::JsonValue::String("Project:Foo".to_owned()),
        );
        storage
            .write_memory(MemoryWrite {
                frontmatter: fm.clone(),
                content: "old imported fact".to_owned(),
            })
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let jobs = queue
            .claim("trigger", &["memory", "entity"], 10, 60_000, 3)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            jobs.len(),
            2,
            "native writes must atomically enqueue both jobs even with historical timestamps"
        );
        for job in &jobs {
            queue.complete(job).await.unwrap_or_else(|e| panic!("{e}"));
        }
        storage
            .record_access("trigger-memory", "2026-10-23T00:00:00.000Z")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            queue
                .count("trigger")
                .await
                .unwrap_or_else(|e| panic!("{e}")),
            0,
            "reads must not dirty maintenance"
        );
        let backend = store.backend();
        let result = backend
            .transaction_result(|| async {
                storage
                    .write_memory(MemoryWrite {
                        frontmatter: fm.clone(),
                        content: "rolled back change".to_owned(),
                    })
                    .await?;
                Err::<(), StoreError>(StoreError::message("abort fixture transaction"))
            })
            .await;
        assert!(result.is_err());
        assert_eq!(
            queue
                .count("trigger")
                .await
                .unwrap_or_else(|e| panic!("{e}")),
            0,
            "rollback must remove the dirty jobs too"
        );
        let source = storage
            .get_memory_by_id("trigger-memory", Some("trigger"))
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .unwrap_or_else(|| panic!("trigger memory disappeared"));
        let mut moved = source.frontmatter.clone();
        moved.set(
            "namespace",
            memory_core::js_json::JsonValue::String("moved".to_owned()),
        );
        storage
            .move_memory(
                &source,
                MemoryWrite {
                    frontmatter: moved,
                    content: source.content.clone(),
                },
            )
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let old_jobs = queue
            .claim("trigger", &["memory", "entity"], 10, 60_000, 3)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            old_jobs.len(),
            2,
            "moving must dirty the source namespace too"
        );
        for job in old_jobs {
            let payload: serde_json::Value =
                serde_json::from_str(&job.payload).unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(payload["deleted"], true);
        }
        assert_eq!(
            queue.count("moved").await.unwrap_or_else(|e| panic!("{e}")),
            2
        );
        let conn = store
            .backend()
            .work_client()
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let version: i32 = conn
            .client()
            .query_one("select version from schema_version", &[])
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .get(0);
        assert_eq!(version, 3);
        conn.client()
            .batch_execute(&format!("drop schema {schema} cascade"))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        drop(conn);
        store.close().await.unwrap_or_else(|e| panic!("{e}"));
    }

    use crate::jobs::AnyJobQueue;
}
