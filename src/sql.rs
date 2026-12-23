//! Optional SQL Server access (feature `mssql`, pure-Rust TDS via tiberius), so a test can pull
//! the expected values from the database and compare them with what the page shows.
//!
//! The read-only guard ([`check_read_only`]) and [`json_text`] are always built; `Sql` needs
//! the `mssql` feature.
//!
//! The connection string comes from the caller (normally an environment variable such as
//! `PNEUMATIC_MSSQL`), in ADO.NET form:
//! `Server=tcp:sqlhost,1433;Database=TestDb;User Id=qa_reader;Password=...;TrustServerCertificate=true`
//! Use a login that can only read (db_datareader).

use serde_json::Value;
#[cfg(feature = "mssql")]
use {
    anyhow::{Context, Result},
    serde_json::Map,
    tiberius::{Client, ColumnData, Config},
    tokio::net::TcpStream,
    tokio_util::compat::{Compat, TokioAsyncWriteCompatExt},
};

#[cfg(feature = "mssql")]
pub struct Sql {
    client: Client<Compat<TcpStream>>,
}

#[cfg(feature = "mssql")]
impl Sql {
    /// Connect with an ADO.NET connection string.
    pub async fn connect(conn: &str) -> Result<Self> {
        let config =
            Config::from_ado_string(conn).context("parsing the SQL Server connection string")?;
        let tcp = TcpStream::connect(config.get_addr())
            .await
            .with_context(|| format!("connecting to {}", config.get_addr()))?;
        tcp.set_nodelay(true)?;
        let client = Client::connect(config, tcp.compat_write()).await?;
        Ok(Self { client })
    }

    /// Connect using the connection string in an environment variable.
    pub async fn from_env(var: &str) -> Result<Self> {
        let conn = std::env::var(var).with_context(|| format!("{var} is not set"))?;
        Self::connect(&conn).await
    }

    /// Run a query with string parameters (`@P1`, `@P2`, ...) and get the first result set as
    /// JSON objects keyed by column name.
    pub async fn query_json(
        &mut self,
        sql: &str,
        params: &[&str],
    ) -> Result<Vec<Map<String, Value>>> {
        let p: Vec<&dyn tiberius::ToSql> =
            params.iter().map(|s| s as &dyn tiberius::ToSql).collect();
        let rows = self
            .client
            .query(sql, &p)
            .await?
            .into_first_result()
            .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let names: Vec<String> = row.columns().iter().map(|c| c.name().to_string()).collect();
            let mut obj = Map::new();
            for (name, data) in names.into_iter().zip(row) {
                obj.insert(name, column_to_json(&data));
            }
            out.push(obj);
        }
        Ok(out)
    }

    /// First column of the first row as text (empty when there is no row or it is NULL).
    pub async fn scalar_string(&mut self, sql: &str, params: &[&str]) -> Result<String> {
        let rows = self.query_json(sql, params).await?;
        Ok(rows
            .first()
            .and_then(|r| r.values().next())
            .map(json_text)
            .unwrap_or_default())
    }

    /// One column of every row as text, to compare with a column on the page.
    pub async fn column_strings(&mut self, sql: &str, params: &[&str]) -> Result<Vec<String>> {
        let rows = self.query_json(sql, params).await?;
        Ok(rows
            .iter()
            .map(|r| r.values().next().map(json_text).unwrap_or_default())
            .collect())
    }

    /// Same as [`Sql::query_json`] but refuses anything that is not a single SELECT/WITH query.
    /// Used by the MCP server so an agent cannot change test data by accident.
    pub async fn query_read_only(
        &mut self,
        sql: &str,
        params: &[&str],
    ) -> Result<Vec<Map<String, Value>>> {
        check_read_only(sql)?;
        self.query_json(sql, params).await
    }

    pub fn client(&mut self) -> &mut Client<Compat<TcpStream>> {
        &mut self.client
    }
}

/// Text form of a JSON value as a page would show it (strings without quotes).
pub fn json_text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// A SQL Server error message without the data some of them quote: a failed conversion, an
/// overflow, a truncation and a duplicate key each name the offending value, which may be a
/// patient's. Object names stay, so the message still says what to fix.
pub fn without_values(msg: &str) -> String {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    // greedy up to the line's last quote or bracket: a value can contain either
    let re = RE.get_or_init(|| {
        regex::Regex::new(r"(?i)\b(values?:?\s+(?:is\s+)?)(?:'.*'|\(.*\))")
            .expect("a valid pattern")
    });
    re.replace_all(msg, "${1}(not shown)").into_owned()
}

#[cfg(feature = "mssql")]
pub(crate) fn column_to_json(d: &ColumnData<'_>) -> Value {
    use tiberius::time::chrono::{DateTime, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime};
    match d {
        ColumnData::U8(v) => v.map(Value::from).unwrap_or(Value::Null),
        ColumnData::I16(v) => v.map(Value::from).unwrap_or(Value::Null),
        ColumnData::I32(v) => v.map(Value::from).unwrap_or(Value::Null),
        ColumnData::I64(v) => v.map(Value::from).unwrap_or(Value::Null),
        ColumnData::F32(v) => v.map(|x| Value::from(x as f64)).unwrap_or(Value::Null),
        ColumnData::F64(v) => v.map(Value::from).unwrap_or(Value::Null),
        ColumnData::Bit(v) => v.map(Value::from).unwrap_or(Value::Null),
        ColumnData::String(v) => v
            .as_ref()
            .map(|s| Value::from(s.to_string()))
            .unwrap_or(Value::Null),
        ColumnData::Guid(v) => v.map(|g| Value::from(g.to_string())).unwrap_or(Value::Null),
        ColumnData::Numeric(v) => v.map(|n| Value::from(n.to_string())).unwrap_or(Value::Null),
        ColumnData::Binary(v) => v
            .as_ref()
            .map(|b| {
                Value::from(format!(
                    "0x{}",
                    b.iter().map(|x| format!("{x:02X}")).collect::<String>()
                ))
            })
            .unwrap_or(Value::Null),
        ColumnData::Xml(v) => v
            .as_ref()
            .map(|x| Value::from(x.to_string()))
            .unwrap_or(Value::Null),
        ColumnData::DateTime(x) => owned_text::<NaiveDateTime>(ColumnData::DateTime(*x)),
        ColumnData::SmallDateTime(x) => owned_text::<NaiveDateTime>(ColumnData::SmallDateTime(*x)),
        ColumnData::DateTime2(x) => owned_text::<NaiveDateTime>(ColumnData::DateTime2(*x)),
        ColumnData::Date(x) => owned_text::<NaiveDate>(ColumnData::Date(*x)),
        ColumnData::Time(x) => owned_text::<NaiveTime>(ColumnData::Time(*x)),
        ColumnData::DateTimeOffset(x) => {
            <DateTime<FixedOffset> as tiberius::FromSqlOwned>::from_sql_owned(
                ColumnData::DateTimeOffset(*x),
            )
            .ok()
            .flatten()
            .map(|t| Value::from(t.to_rfc3339()))
            .unwrap_or(Value::Null)
        }
    }
}

#[cfg(feature = "mssql")]
fn owned_text<T: tiberius::FromSqlOwned + ToString>(d: ColumnData<'static>) -> Value {
    T::from_sql_owned(d)
        .ok()
        .flatten()
        .map(|t| Value::from(t.to_string()))
        .unwrap_or(Value::Null)
}

pub use crate::readonly::check_read_only;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_errors_lose_their_values_and_keep_object_names() {
        for (msg, want) in [
            (
                "Conversion failed when converting the varchar value 'O'Brien, Ann' to data type int.",
                "Conversion failed when converting the varchar value (not shown) to data type int.",
            ),
            (
                "Cannot insert duplicate key row in object 'dbo.P'. The duplicate key value is (Doe (Jr), 7).",
                "Cannot insert duplicate key row in object 'dbo.P'. The duplicate key value is (not shown).",
            ),
            (
                "Truncated value: 'Example, Al'.",
                "Truncated value: (not shown).",
            ),
            (
                "Invalid object name 'dbo.Census'.",
                "Invalid object name 'dbo.Census'.",
            ),
        ] {
            assert_eq!(without_values(msg), want);
        }
    }
}
