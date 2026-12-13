//! Shared SQL execution with driver-specific arguments and optional dialect SQL.

use sqlx::postgres::{PgArguments, PgRow};
use sqlx::sqlite::{SqliteArguments, SqliteRow};
use sqlx::{Arguments, Decode, FromRow, PgConnection, Postgres, Sqlite, SqliteConnection, Type};

use super::{Connection, Pool, Transaction};

pub(crate) enum Executor<'a> {
    Pool(&'a Pool),
    Postgres(&'a mut PgConnection),
    Sqlite(&'a mut SqliteConnection),
}

impl<'a> From<&'a Pool> for Executor<'a> {
    fn from(pool: &'a Pool) -> Self {
        Self::Pool(pool)
    }
}

impl<'a> From<&'a mut Connection> for Executor<'a> {
    fn from(conn: &'a mut Connection) -> Self {
        match conn {
            Connection::Postgres(conn) => Self::Postgres(conn),
            Connection::Sqlite(conn) => Self::Sqlite(conn),
        }
    }
}

impl<'a> From<&'a mut Transaction<'_>> for Executor<'a> {
    fn from(tx: &'a mut Transaction<'_>) -> Self {
        match tx {
            Transaction::Postgres(tx) => Self::Postgres(tx),
            Transaction::Sqlite(tx) => Self::Sqlite(tx),
        }
    }
}

pub(crate) struct Statement {
    postgres_sql: &'static str,
    sqlite_sql: &'static str,
    postgres_args: PgArguments,
    sqlite_args: SqliteArguments,
    error: Option<sqlx::Error>,
}

pub(crate) struct Rows<O>(Statement, std::marker::PhantomData<O>);
pub(crate) struct Scalar<O>(Rows<(O,)>);

pub(crate) fn query(sql: &'static str) -> Statement {
    Statement {
        postgres_sql: sql,
        sqlite_sql: sql,
        postgres_args: PgArguments::default(),
        sqlite_args: SqliteArguments::default(),
        error: None,
    }
}

pub(crate) fn query_as<O>(sql: &'static str) -> Rows<O> {
    Rows(query(sql), std::marker::PhantomData)
}

pub(crate) fn query_scalar<O>(sql: &'static str) -> Scalar<O> {
    Scalar(query_as(sql))
}

macro_rules! run {
    ($stmt:expr, $executor:expr, $method:ident, $query:ident) => {{
        let Statement {
            postgres_sql,
            sqlite_sql,
            postgres_args,
            sqlite_args,
            error,
        } = $stmt;
        if let Some(error) = error {
            return Err(error);
        }
        match $executor.into() {
            Executor::Pool(Pool::Postgres(pool)) => {
                sqlx::$query(postgres_sql, postgres_args)
                    .$method(pool)
                    .await
            }
            Executor::Pool(Pool::Sqlite(pool)) => {
                sqlx::$query(sqlite_sql, sqlite_args).$method(pool).await
            }
            Executor::Postgres(conn) => {
                sqlx::$query(postgres_sql, postgres_args)
                    .$method(conn)
                    .await
            }
            Executor::Sqlite(conn) => sqlx::$query(sqlite_sql, sqlite_args).$method(conn).await,
        }
    }};
}

pub(crate) trait Bind: Send {
    fn add(
        self,
        pg: &mut PgArguments,
        sqlite: &mut SqliteArguments,
    ) -> Result<(), sqlx::error::BoxDynError>;
}

macro_rules! bind_owned {
    ($($ty:ty),+ $(,)?) => {$(
        impl Bind for $ty {
            fn add(self, pg: &mut PgArguments, sqlite: &mut SqliteArguments) -> Result<(), sqlx::error::BoxDynError> {
                pg.add(self.clone())?;
                sqlite.add(self)
            }
        }

        impl Bind for Option<$ty> {
            fn add(self, pg: &mut PgArguments, sqlite: &mut SqliteArguments) -> Result<(), sqlx::error::BoxDynError> {
                pg.add(self.clone())?;
                sqlite.add(self)
            }
        }
    )+};
}

bind_owned!(String, i16, i32, i64, f64, bool, serde_json::Value, Vec<u8>);

impl Bind for &str {
    fn add(
        self,
        pg: &mut PgArguments,
        sqlite: &mut SqliteArguments,
    ) -> Result<(), sqlx::error::BoxDynError> {
        pg.add(self)?;
        sqlite.add(self.to_owned())
    }
}

impl Bind for Option<&str> {
    fn add(
        self,
        pg: &mut PgArguments,
        sqlite: &mut SqliteArguments,
    ) -> Result<(), sqlx::error::BoxDynError> {
        pg.add(self)?;
        sqlite.add(self.map(str::to_owned))
    }
}

impl<T: Bind + Clone + Sync> Bind for &T {
    fn add(
        self,
        pg: &mut PgArguments,
        sqlite: &mut SqliteArguments,
    ) -> Result<(), sqlx::error::BoxDynError> {
        self.clone().add(pg, sqlite)
    }
}

impl Bind for Vec<String> {
    fn add(
        self,
        pg: &mut PgArguments,
        sqlite: &mut SqliteArguments,
    ) -> Result<(), sqlx::error::BoxDynError> {
        let json = serde_json::to_string(&self)?;
        pg.add(self)?;
        sqlite.add(json)
    }
}

impl Bind for Option<Vec<String>> {
    fn add(
        self,
        pg: &mut PgArguments,
        sqlite: &mut SqliteArguments,
    ) -> Result<(), sqlx::error::BoxDynError> {
        let json = self.as_ref().map(serde_json::to_string).transpose()?;
        pg.add(self)?;
        sqlite.add(json)
    }
}

impl Bind for Vec<&str> {
    fn add(
        self,
        pg: &mut PgArguments,
        sqlite: &mut SqliteArguments,
    ) -> Result<(), sqlx::error::BoxDynError> {
        let json = serde_json::to_string(&self)?;
        pg.add(self)?;
        sqlite.add(json)
    }
}

type Timestamp = chrono::DateTime<chrono::Utc>;

fn timestamp_text(value: Timestamp) -> String {
    value.to_rfc3339_opts(chrono::SecondsFormat::Micros, false)
}

impl Bind for Timestamp {
    fn add(
        self,
        pg: &mut PgArguments,
        sqlite: &mut SqliteArguments,
    ) -> Result<(), sqlx::error::BoxDynError> {
        pg.add(self)?;
        sqlite.add(timestamp_text(self))
    }
}

impl Bind for Option<Timestamp> {
    fn add(
        self,
        pg: &mut PgArguments,
        sqlite: &mut SqliteArguments,
    ) -> Result<(), sqlx::error::BoxDynError> {
        pg.add(self)?;
        sqlite.add(self.map(timestamp_text))
    }
}

/// PostgreSQL stores lists as text arrays. SQLite stores the same lists as JSON.
#[derive(Clone, serde::Serialize)]
#[serde(transparent)]
pub(crate) struct TextList(pub Vec<String>);

impl Type<Postgres> for TextList {
    fn type_info() -> <Postgres as sqlx::Database>::TypeInfo {
        <Vec<String> as Type<Postgres>>::type_info()
    }
}

impl<'r> Decode<'r, Postgres> for TextList {
    fn decode(
        value: <Postgres as sqlx::Database>::ValueRef<'r>,
    ) -> Result<Self, sqlx::error::BoxDynError> {
        Vec::<String>::decode(value).map(Self)
    }
}

impl Type<Sqlite> for TextList {
    fn type_info() -> <Sqlite as sqlx::Database>::TypeInfo {
        <String as Type<Sqlite>>::type_info()
    }
}

impl<'r> Decode<'r, Sqlite> for TextList {
    fn decode(
        value: <Sqlite as sqlx::Database>::ValueRef<'r>,
    ) -> Result<Self, sqlx::error::BoxDynError> {
        Ok(Self(serde_json::from_str(
            <&str as Decode<'r, Sqlite>>::decode(value)?,
        )?))
    }
}

impl Statement {
    pub(crate) fn sqlite(mut self, sql: &'static str) -> Self {
        self.sqlite_sql = sql;
        self
    }

    pub(crate) fn bind(mut self, value: impl Bind) -> Self {
        if self.error.is_none() {
            self.error = value
                .add(&mut self.postgres_args, &mut self.sqlite_args)
                .err()
                .map(sqlx::Error::Encode);
        }
        self
    }

    pub(crate) async fn execute<'a>(
        self,
        executor: impl Into<Executor<'a>>,
    ) -> Result<Affected, sqlx::Error> {
        let Statement {
            postgres_sql,
            sqlite_sql,
            postgres_args,
            sqlite_args,
            error,
        } = self;
        if let Some(error) = error {
            return Err(error);
        }
        let affected = match executor.into() {
            Executor::Pool(Pool::Postgres(pool)) => sqlx::query_with(postgres_sql, postgres_args)
                .execute(pool)
                .await?
                .rows_affected(),
            Executor::Pool(Pool::Sqlite(pool)) => sqlx::query_with(sqlite_sql, sqlite_args)
                .execute(pool)
                .await?
                .rows_affected(),
            Executor::Postgres(conn) => sqlx::query_with(postgres_sql, postgres_args)
                .execute(conn)
                .await?
                .rows_affected(),
            Executor::Sqlite(conn) => sqlx::query_with(sqlite_sql, sqlite_args)
                .execute(conn)
                .await?
                .rows_affected(),
        };
        Ok(Affected(affected))
    }
}

pub(crate) struct Affected(u64);

impl Affected {
    pub(crate) fn rows_affected(&self) -> u64 {
        self.0
    }
}

impl<O> Rows<O>
where
    O: Send + Unpin + for<'r> FromRow<'r, PgRow> + for<'r> FromRow<'r, SqliteRow>,
{
    pub(crate) fn sqlite(self, sql: &'static str) -> Self {
        Self(self.0.sqlite(sql), self.1)
    }

    pub(crate) fn bind(self, value: impl Bind) -> Self {
        Self(self.0.bind(value), self.1)
    }

    pub(crate) async fn fetch_one<'a>(
        self,
        executor: impl Into<Executor<'a>>,
    ) -> Result<O, sqlx::Error> {
        run!(self.0, executor, fetch_one, query_as_with)
    }

    pub(crate) async fn fetch_optional<'a>(
        self,
        executor: impl Into<Executor<'a>>,
    ) -> Result<Option<O>, sqlx::Error> {
        run!(self.0, executor, fetch_optional, query_as_with)
    }

    pub(crate) async fn fetch_all<'a>(
        self,
        executor: impl Into<Executor<'a>>,
    ) -> Result<Vec<O>, sqlx::Error> {
        run!(self.0, executor, fetch_all, query_as_with)
    }
}

impl<O> Scalar<O>
where
    O: Send
        + Unpin
        + Type<Postgres>
        + Type<Sqlite>
        + for<'r> Decode<'r, Postgres>
        + for<'r> Decode<'r, Sqlite>,
{
    pub(crate) fn sqlite(self, sql: &'static str) -> Self {
        Self(self.0.sqlite(sql))
    }

    pub(crate) fn bind(self, value: impl Bind) -> Self {
        Self(self.0.bind(value))
    }

    pub(crate) async fn fetch_one<'a>(
        self,
        executor: impl Into<Executor<'a>>,
    ) -> Result<O, sqlx::Error> {
        self.0.fetch_one(executor).await.map(|(value,)| value)
    }

    pub(crate) async fn fetch_optional<'a>(
        self,
        executor: impl Into<Executor<'a>>,
    ) -> Result<Option<O>, sqlx::Error> {
        self.0
            .fetch_optional(executor)
            .await
            .map(|row| row.map(|(value,)| value))
    }

    pub(crate) async fn fetch_all<'a>(
        self,
        executor: impl Into<Executor<'a>>,
    ) -> Result<Vec<O>, sqlx::Error> {
        self.0
            .fetch_all(executor)
            .await
            .map(|rows| rows.into_iter().map(|(value,)| value).collect())
    }
}
