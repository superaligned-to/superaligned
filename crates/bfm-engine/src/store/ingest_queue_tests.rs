use std::sync::Arc;

use crate::store::ingest_queue::{
    EnqueueError, Enqueued, IngestQueueStore, NewItem, Stats, Status,
};

fn turn(session: &str, ext: Option<&str>) -> NewItem {
    NewItem {
        external_id: ext.map(str::to_owned),
        session: Some(session.to_owned()),
        ..NewItem::queued("hook", "turn", "2026-11-11T00:00:00.000Z", "{}".to_owned())
    }
}

fn ok<T>(e: crate::store::port::StoreError) -> T {
    panic!("{e}")
}

pub(crate) async fn contract<Q: IngestQueueStore + 'static>(q: Arc<Q>) {
    let first = q
        .enqueue(&[turn("s1", Some("o1"))], None, 1_000)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let Enqueued::Accepted(id1) = first[0] else {
        panic!("first send is accepted")
    };
    let again = q
        .enqueue(&[turn("s1", Some("o1"))], None, 1_001)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(again, vec![Enqueued::Duplicate(id1)]);
    let other = q
        .enqueue(&[turn("s3", Some("o2"))], None, 1_002)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(matches!(other[0], Enqueued::Accepted(_)));
    let anon = q
        .enqueue(&[turn("s2", None), turn("s2", None)], None, 1_003)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(anon.iter().all(|e| matches!(e, Enqueued::Accepted(_))));

    let claimed = NewItem {
        status: Status::Claimed,
        claimed_by: Some("w1".to_owned()),
        lease_until_ms: Some(5_000),
        ..turn("s4", Some("o3"))
    };
    let done = NewItem {
        status: Status::Done,
        ..turn("s4", Some("o4"))
    };
    let failed = NewItem {
        status: Status::Failed,
        last_error: Some("boom".to_owned()),
        ..turn("s4", Some("o5"))
    };
    let extra = q
        .enqueue(&[claimed, done, failed], None, 1_004)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(extra.iter().all(|e| matches!(e, Enqueued::Accepted(_))));

    let st = q.stats().await.unwrap_or_else(ok);
    assert_eq!(
        st,
        Stats {
            queued: 4,
            claimed: 1,
            done: 1,
            failed: 1,
            oldest_queued_ms: Some(1_000),
        }
    );
}

pub(crate) async fn depth_limit<Q: IngestQueueStore + 'static>(q: Arc<Q>) {
    for n in 0..3 {
        q.enqueue(&[turn("s", Some(&format!("e{n}")))], Some(3), 1_000)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }
    match q.enqueue(&[turn("s", Some("e3"))], Some(3), 1_001).await {
        Err(EnqueueError::Full { depth, max }) => assert_eq!((depth, max), (3, 3)),
        other => panic!("a full queue refuses: {other:?}"),
    }
    let st = q.stats().await.unwrap_or_else(ok);
    assert_eq!(st.queued, 3);
}
