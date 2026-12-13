use superaligned_engine::store::postgres::{PostgresOptions, open_postgres_storage};
use superaligned_tests::stored_graph::run;

const SEEDS: [u64; 4] = [1, 7, 42, 20_261_107];
const STEPS: usize = 120;

#[tokio::test]
async fn postgres_keeps_its_graph_rows_in_step_with_the_records() {
    let Some(url) = superaligned_engine::core::compat::env_var("SUPERALIGNED_TEST_DATABASE_URL")
    else {
        eprintln!("note: PostgreSQL lane skipped (set SUPERALIGNED_TEST_DATABASE_URL)");
        return;
    };
    for seed in SEEDS {
        let schema = format!("test_graph_{seed}_{}", std::process::id());
        let store = open_postgres_storage(PostgresOptions {
            url: url.clone(),
            schema: Some(schema.clone()),
            pool_max: None,
            index: superaligned_engine::store::port::EmbeddingIndex::Scan,
        })
        .await
        .unwrap_or_else(|e| panic!("{e}"));
        run(&store.storage(), seed, STEPS).await;
        store.close().await.unwrap_or_else(|e| panic!("{e}"));
        let (client, conn) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let task = tokio::spawn(conn);
        client
            .execute(&format!("drop schema {schema} cascade"), &[])
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        drop(client);
        let _ = task.await;
    }
}
