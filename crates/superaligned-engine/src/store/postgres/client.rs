use std::future::Future;
use std::pin::pin;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures_util::TryStreamExt;
use tokio_postgres::types::{ToSql, Type};
use tokio_postgres::{Error, NoTls, Row};
use tokio_postgres_rustls::MakeRustlsConnect;

pub(crate) trait Scalar {
    const TYPE: Type;
    const LIST: Type;
}

macro_rules! scalars {
    ($($rust:ty => $one:ident, $many:ident;)*) => {$(
        impl Scalar for $rust {
            const TYPE: Type = Type::$one;
            const LIST: Type = Type::$many;
        }
    )*};
}

scalars! {
    str => TEXT, TEXT_ARRAY;
    String => TEXT, TEXT_ARRAY;
    [u8] => BYTEA, BYTEA_ARRAY;
    bool => BOOL, BOOL_ARRAY;
    i16 => INT2, INT2_ARRAY;
    i32 => INT4, INT4_ARRAY;
    i64 => INT8, INT8_ARRAY;
    f64 => FLOAT8, FLOAT8_ARRAY;
}

impl<T: Scalar + ?Sized> Scalar for &T {
    const TYPE: Type = T::TYPE;
    const LIST: Type = T::LIST;
}

impl<T: Scalar> Scalar for Option<T> {
    const TYPE: Type = T::TYPE;
    const LIST: Type = T::LIST;
}

pub(crate) trait Param: ToSql + Sync {
    fn pg_type(&self) -> Type;
}

impl<T: Scalar + ToSql + Sync> Param for T {
    fn pg_type(&self) -> Type {
        T::TYPE
    }
}

impl<T: Scalar + ToSql + Sync> Param for Vec<T> {
    fn pg_type(&self) -> Type {
        T::LIST
    }
}

impl<T: Scalar + ToSql + Sync> Param for &Vec<T> {
    fn pg_type(&self) -> Type {
        T::LIST
    }
}

impl<T: Scalar + ToSql + Sync> Param for &[T] {
    fn pg_type(&self) -> Type {
        T::LIST
    }
}

fn typed<'a>(params: &[&'a dyn Param]) -> Vec<(&'a (dyn ToSql + Sync), Type)> {
    params
        .iter()
        .map(|p| (*p as &(dyn ToSql + Sync), p.pg_type()))
        .collect()
}

pub(crate) struct Client {
    raw: tokio_postgres::Client,
    tls: Option<MakeRustlsConnect>,
    open: AtomicUsize,
}

impl Client {
    pub(crate) fn new(raw: tokio_postgres::Client, tls: Option<MakeRustlsConnect>) -> Self {
        Self {
            raw,
            tls,
            open: AtomicUsize::new(0),
        }
    }

    async fn run<T>(&self, statement: impl Future<Output = Result<T, Error>>) -> Result<T, Error> {
        self.open.fetch_add(1, Ordering::SeqCst);
        let out = statement.await;
        self.open.fetch_sub(1, Ordering::SeqCst);
        out
    }

    pub(crate) fn is_busy(&self) -> bool {
        self.open.load(Ordering::SeqCst) > 0
    }

    pub(crate) fn cancel(&self) -> impl Future<Output = ()> + use<> {
        let token = self.raw.cancel_token();
        let tls = self.tls.clone();
        async move {
            let _ = match tls {
                Some(tls) => token.cancel_query(tls).await,
                None => token.cancel_query(NoTls).await,
            };
        }
    }

    pub(crate) async fn query(&self, sql: &str, params: &[&dyn Param]) -> Result<Vec<Row>, Error> {
        self.run(self.raw.query_typed(sql, &typed(params))).await
    }

    pub(crate) async fn query_one(&self, sql: &str, params: &[&dyn Param]) -> Result<Row, Error> {
        self.run(self.raw.query_typed_one(sql, &typed(params)))
            .await
    }

    pub(crate) async fn query_opt(
        &self,
        sql: &str,
        params: &[&dyn Param],
    ) -> Result<Option<Row>, Error> {
        self.run(self.raw.query_typed_opt(sql, &typed(params)))
            .await
    }

    pub(crate) async fn each(
        &self,
        sql: &str,
        params: &[&dyn Param],
        mut visit: impl FnMut(&Row),
    ) -> Result<(), Error> {
        self.run(async {
            let mut rows = pin!(self.raw.query_typed_raw(sql, typed(params)).await?);
            while let Some(row) = rows.try_next().await? {
                visit(&row);
            }
            Ok(())
        })
        .await
    }

    pub(crate) async fn execute(&self, sql: &str, params: &[&dyn Param]) -> Result<u64, Error> {
        self.run(self.raw.execute_typed(sql, &typed(params))).await
    }

    pub(crate) async fn batch_execute(&self, sql: &str) -> Result<(), Error> {
        self.run(self.raw.batch_execute(sql)).await
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.raw.is_closed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_statement_is_sent_with_its_types_and_leaves_no_name_behind() {
        let Some(url) = crate::core::compat::env_var("SUPERALIGNED_TEST_DATABASE_URL") else {
            eprintln!("client test skipped: SUPERALIGNED_TEST_DATABASE_URL is unset");
            return;
        };
        let (raw, driver) = crate::store::tests_support::connect(&url).await;
        let client = Client::new(raw, None);
        let (text, none, bytes) = ("a".to_owned(), None::<&str>, [1_u8, 2].as_slice());
        let (texts, options) = (vec!["a", "b"], vec![Some("a".to_owned()), None]);
        let (empty, ints): (&[String], &Vec<i64>) = (&[], &vec![1]);
        let params: [(&dyn Param, &str); 13] = [
            (&"a", "text"),
            (&text, "text"),
            (&none, "text"),
            (&bytes, "bytea"),
            (&true, "boolean"),
            (&1_i16, "smallint"),
            (&1_i32, "integer"),
            (&Some(1_i64), "bigint"),
            (&1.5_f64, "double precision"),
            (&texts, "text[]"),
            (&options, "text[]"),
            (&empty, "text[]"),
            (&ints, "bigint[]"),
        ];
        for (param, kind) in params {
            let row = client
                .query_one("select pg_typeof($1)::text", &[param])
                .await
                .unwrap_or_else(|e| panic!("{kind}: {e}"));
            assert_eq!(row.get::<_, String>(0), kind);
        }
        let named = client
            .query_one("select count(*) from pg_prepared_statements", &[])
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(named.get::<_, i64>(0), 0);
        drop(client);
        let _ = driver.await;
    }
}
