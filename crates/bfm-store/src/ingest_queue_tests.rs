use std::collections::HashSet;
use std::sync::Arc;

use crate::ingest_queue::{
    Claim, EnqueueError, Enqueued, IngestQueueStore, NewItem, Stats, Status, backoff_ms,
};

fn turn(ns: &str, session: &str, ext: Option<&str>) -> NewItem {
    NewItem {
        external_id: ext.map(str::to_owned),
        session: Some(session.to_owned()),
        ..NewItem::queued(
            ns,
            "hook",
            "turn",
            "2026-11-11T00:00:00.000Z",
            "{}".to_owned(),
        )
    }
}

fn ids(items: &[crate::ingest_queue::Item]) -> Vec<i64> {
    items.iter().map(|i| i.id).collect()
}

fn ok<T>(e: crate::port::StoreError) -> T {
    panic!("{e}")
}

pub(crate) async fn contract<Q: IngestQueueStore + 'static>(q: Arc<Q>) {
    let first = q
        .enqueue(&[turn("a", "s1", Some("o1"))], None, 1_000)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let Enqueued::Accepted(id1) = first[0] else {
        panic!("first send is accepted")
    };
    let again = q
        .enqueue(&[turn("a", "s1", Some("o1"))], None, 1_001)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(again, vec![Enqueued::Duplicate(id1)]);
    let other_ns = q
        .enqueue(&[turn("b", "s1", Some("o1"))], None, 1_002)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(matches!(other_ns[0], Enqueued::Accepted(_)));
    let anon = q
        .enqueue(&[turn("a", "s2", None), turn("a", "s2", None)], None, 1_003)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(anon.iter().all(|e| matches!(e, Enqueued::Accepted(_))));

    let st = q.stats(None).await.unwrap_or_else(ok);
    assert_eq!(
        st,
        Stats {
            queued: 4,
            oldest_queued_ms: Some(1_000),
            ..Stats::default()
        }
    );
    assert_eq!(q.stats(Some("b")).await.unwrap_or_else(ok).queued, 1);

    let groups = q.groups("turn", 2_000, 10).await.unwrap_or_else(ok);
    assert_eq!(groups.len(), 3);
    assert_eq!((groups[0].namespace.as_str(), groups[0].queued), ("a", 1));

    let mine = q
        .claim(
            Claim {
                namespace: Some("a"),
                session: Some("s2"),
                kind: Some("turn"),
            },
            10,
            "w1",
            5_000,
            2_000,
        )
        .await
        .unwrap_or_else(ok);
    assert_eq!(mine.len(), 2);
    assert!(mine.windows(2).all(|w| w[0].id < w[1].id));
    assert!(mine.iter().all(|i| i.status == Status::Claimed));
    assert!(mine.iter().all(|i| i.claimed_by.as_deref() == Some("w1")));
    assert_eq!(mine[0].lease_until_ms, Some(7_000));
    let rest = q
        .claim(Claim::default(), 10, "w2", 5_000, 2_000)
        .await
        .unwrap_or_else(ok);
    assert_eq!(rest.len(), 2, "claimed items are not claimed twice");
    let none = q
        .claim(Claim::default(), 10, "w3", 5_000, 2_000)
        .await
        .unwrap_or_else(ok);
    assert!(none.is_empty());

    assert_eq!(
        q.extend(&ids(&mine), "w1", 9_000, 3_000)
            .await
            .unwrap_or_else(ok),
        2
    );
    assert_eq!(
        q.extend(&ids(&mine), "w9", 9_000, 3_000)
            .await
            .unwrap_or_else(ok),
        0
    );
    assert_eq!(
        q.release_expired(8_000, 5).await.unwrap_or_else(ok),
        2,
        "the two w2 claims expired at 7000, the extended pair did not"
    );
    let st = q.stats(None).await.unwrap_or_else(ok);
    assert_eq!((st.queued, st.claimed), (2, 2));
    let back = q
        .list(Some(Status::Queued), None, 0, 10)
        .await
        .unwrap_or_else(ok);
    assert!(back.iter().all(|i| i.attempts == 1));
    assert!(
        back.iter()
            .all(|i| i.last_error.as_deref() == Some("lease expired"))
    );

    assert_eq!(q.complete(&ids(&mine), 9_000).await.unwrap_or_else(ok), 2);
    assert_eq!(q.complete(&[], 9_000).await.unwrap_or_else(ok), 0);

    let one = q
        .claim(Claim::default(), 1, "w4", 5_000, 10_000)
        .await
        .unwrap_or_else(ok);
    assert_eq!(one.len(), 1);
    let id = one[0].id;
    assert_eq!(q.release(&[id], 10_100).await.unwrap_or_else(ok), 1);
    let one = q
        .claim(Claim::default(), 1, "w4", 5_000, 10_200)
        .await
        .unwrap_or_else(ok);
    assert_eq!(one[0].attempts, 1, "a release is not an attempt");

    let f = q
        .fail(&[id], "boom", 20_000, 3, 1_000)
        .await
        .unwrap_or_else(ok);
    assert_eq!((f.retried, f.failed), (1, 0));
    let held = q
        .list(Some(Status::Queued), None, 0, 10)
        .await
        .unwrap_or_else(ok);
    let it = held
        .iter()
        .find(|i| i.id == id)
        .unwrap_or_else(|| panic!("the failed item is queued again"));
    assert_eq!(it.attempts, 2);
    assert_eq!(it.not_before_ms, 20_000 + backoff_ms(1, 1_000));
    assert_eq!(it.last_error.as_deref(), Some("boom"));
    let early = q
        .claim(Claim::default(), 10, "w5", 5_000, 20_000)
        .await
        .unwrap_or_else(ok);
    assert!(
        early.iter().all(|i| i.id != id),
        "an item in backoff is not claimable"
    );
    q.release(&ids(&early), 20_000).await.unwrap_or_else(ok);
    assert_eq!(
        q.claim_ids(&[id], "w6", 5_000, 20_000)
            .await
            .unwrap_or_else(ok),
        1,
        "an item can be claimed by id while it waits out a backoff"
    );
    assert_eq!(
        q.claim_ids(&[id], "w7", 5_000, 20_000)
            .await
            .unwrap_or_else(ok),
        0
    );
    q.release(&[id], 20_000).await.unwrap_or_else(ok);
    let due = q
        .claim(Claim::default(), 10, "w5", 5_000, 40_000)
        .await
        .unwrap_or_else(ok);
    let f = q
        .fail(&ids(&due), "boom again", 41_000, 3, 1_000)
        .await
        .unwrap_or_else(ok);
    assert_eq!((due.len(), f.retried, f.failed), (2, 1, 1));
    let failed = q
        .list(Some(Status::Failed), None, 0, 10)
        .await
        .unwrap_or_else(ok);
    assert!(!failed.is_empty());
    assert!(failed.iter().all(|i| i.attempts >= 3));
    let n = q.retry_failed(None, 50_000).await.unwrap_or_else(ok);
    assert_eq!(n, u64::try_from(failed.len()).unwrap_or(0));
    let st = q.stats(None).await.unwrap_or_else(ok);
    assert_eq!(st.failed, 0);

    let all = q.list(None, None, 0, 100).await.unwrap_or_else(ok);
    let page = q.list(None, None, all[1].id, 2).await.unwrap_or_else(ok);
    assert_eq!(page.len(), 2);
    assert_eq!(page[0].id, all[2].id);

    assert!(
        all.iter()
            .filter(|i| i.status == Status::Done)
            .all(|i| i.payload == "{}"),
        "a finished item keeps no turn text"
    );
    let done_ids: Vec<i64> = all
        .iter()
        .filter(|i| i.status == Status::Done)
        .map(|i| i.id)
        .collect();
    assert_eq!(done_ids.len(), 2);
    assert_eq!(q.purge_done(9_000).await.unwrap_or_else(ok), 0);
    assert_eq!(q.purge_done(9_001).await.unwrap_or_else(ok), 2);
    assert_eq!(q.stats(None).await.unwrap_or_else(ok).done, 0);
}

pub(crate) async fn depth_limit<Q: IngestQueueStore + 'static>(q: Arc<Q>) {
    for n in 0..3 {
        q.enqueue(&[turn("a", "s", Some(&format!("e{n}")))], Some(3), 1_000)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }
    match q
        .enqueue(&[turn("a", "s", Some("e3"))], Some(3), 1_001)
        .await
    {
        Err(EnqueueError::Full { depth, max }) => assert_eq!((depth, max), (3, 3)),
        other => panic!("a full queue refuses: {other:?}"),
    }
    let claimed = q
        .claim(Claim::default(), 1, "w", 1_000, 1_002)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        matches!(
            q.enqueue(&[turn("a", "s", Some("e4"))], Some(3), 1_003)
                .await,
            Err(EnqueueError::Full { .. })
        ),
        "a claimed item still counts toward the depth"
    );
    q.complete(&ids(&claimed), 1_004)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        q.enqueue(&[turn("a", "s", Some("e4"))], Some(3), 1_005)
            .await
            .is_ok()
    );
}

pub(crate) async fn concurrent_claims<Q: IngestQueueStore + 'static>(q: Arc<Q>) {
    let items: Vec<NewItem> = (0..60)
        .map(|n| turn("a", &format!("s{}", n % 6), Some(&format!("c{n}"))))
        .collect();
    q.enqueue(&items, None, 1_000)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let mut tasks = Vec::new();
    for w in 0..6 {
        let q = Arc::clone(&q);
        tasks.push(tokio::spawn(async move {
            let mut got = Vec::new();
            loop {
                let batch = q
                    .claim(Claim::default(), 3, &format!("w{w}"), 60_000, 2_000)
                    .await
                    .unwrap_or_else(|e| panic!("{e}"));
                if batch.is_empty() {
                    break;
                }
                got.extend(ids(&batch));
            }
            got
        }));
    }
    let mut seen = HashSet::new();
    let mut total = 0;
    for t in tasks {
        for id in t.await.unwrap_or_else(|e| panic!("{e}")) {
            total += 1;
            assert!(seen.insert(id), "item {id} was claimed twice");
        }
    }
    assert_eq!(total, 60);
    assert_eq!(q.stats(None).await.unwrap_or_default().claimed, 60);
}
