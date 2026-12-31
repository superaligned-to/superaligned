pub(crate) mod changes;
pub mod idempotency;
pub mod port;
pub mod postgres;
pub mod schema;
pub mod testing;

#[cfg(test)]
pub(crate) mod tests_support {
    pub(crate) async fn connect(
        url: &str,
    ) -> (tokio_postgres::Client, tokio::task::JoinHandle<()>) {
        let config: tokio_postgres::Config = url
            .parse()
            .unwrap_or_else(|err| panic!("test database URL: {err}"));
        let (client, connection) = config
            .connect(tokio_postgres::NoTls)
            .await
            .unwrap_or_else(|err| panic!("{err}"));
        let driver = tokio::spawn(async move {
            let _ = connection.await;
        });
        (client, driver)
    }

    pub(crate) async fn drop_schema(url: &str, schema: &str) {
        let (client, driver) = connect(url).await;
        let key = format!("memory:indexes:{schema}");
        for _ in 0..1200 {
            let free: bool = client
                .query_one(super::schema::TRY_ADVISORY_LOCK, &[&key])
                .await
                .unwrap_or_else(|err| panic!("{err:?}"))
                .get(0);
            if free {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        client
            .batch_execute(&format!("drop schema {schema} cascade"))
            .await
            .unwrap_or_else(|err| panic!("{err:?}"));
        drop(client);
        let _ = driver.await;
    }
}
