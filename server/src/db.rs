//! Small helpers so SQLite rows behave like Python's `sqlite3.Row` / `dict(row)`: dynamic
//! types are kept (INTEGER stays an int, REAL a float), and column order is preserved.

use rusqlite::types::{Value as SqlValue, ValueRef};
use rusqlite::{Connection, Params};
use serde_json::{Map, Value};

pub type Row = Map<String, Value>;

pub fn to_json(v: ValueRef<'_>) -> Value {
    match v {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => Value::from(i),
        ValueRef::Real(f) => crate::pyfmt::jf(f),
        ValueRef::Text(t) => Value::String(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Blob(b) => Value::Array(b.iter().map(|x| Value::from(*x)).collect()),
    }
}

/// A JSON value as an SQL parameter (Python's sqlite3 binds bool as int).
pub fn to_sql(v: &Value) -> SqlValue {
    match v {
        Value::Null => SqlValue::Null,
        Value::Bool(b) => SqlValue::Integer(*b as i64),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                SqlValue::Integer(i)
            } else {
                SqlValue::Real(n.as_f64().unwrap_or(0.0))
            }
        }
        Value::String(s) => SqlValue::Text(s.clone()),
        other => SqlValue::Text(other.to_string()),
    }
}

pub fn rows<P: Params>(db: &Connection, sql: &str, params: P) -> rusqlite::Result<Vec<Row>> {
    let mut st = db.prepare_cached(sql)?;
    let names: Vec<String> = st.column_names().iter().map(|s| s.to_string()).collect();
    let mut q = st.query(params)?;
    let mut out = Vec::new();
    while let Some(r) = q.next()? {
        let mut m = Map::new();
        for (i, n) in names.iter().enumerate() {
            m.insert(n.clone(), to_json(r.get_ref(i)?));
        }
        out.push(m);
    }
    Ok(out)
}

pub fn row<P: Params>(db: &Connection, sql: &str, params: P) -> rusqlite::Result<Option<Row>> {
    Ok(rows(db, sql, params)?.into_iter().next())
}

/// First column of the first row (None if there is no row).
pub fn scalar<P: Params>(db: &Connection, sql: &str, params: P) -> rusqlite::Result<Value> {
    let mut st = db.prepare_cached(sql)?;
    let mut q = st.query(params)?;
    Ok(match q.next()? {
        Some(r) => to_json(r.get_ref(0)?),
        None => Value::Null,
    })
}

pub fn count<P: Params>(db: &Connection, sql: &str, params: P) -> rusqlite::Result<i64> {
    Ok(scalar(db, sql, params)?.as_i64().unwrap_or(0))
}

/// Accessors that mirror Python's loose typing.
pub trait RowExt {
    fn v(&self, k: &str) -> Value;
    fn s(&self, k: &str) -> Option<&str>;
    fn f(&self, k: &str) -> Option<f64>;
    fn i(&self, k: &str) -> Option<i64>;
    fn is_null(&self, k: &str) -> bool;
    /// Python truthiness of the column value.
    fn truthy(&self, k: &str) -> bool;
}

impl RowExt for Row {
    fn v(&self, k: &str) -> Value {
        self.get(k).cloned().unwrap_or(Value::Null)
    }
    fn s(&self, k: &str) -> Option<&str> {
        self.get(k).and_then(|v| v.as_str())
    }
    fn f(&self, k: &str) -> Option<f64> {
        self.get(k).and_then(|v| v.as_f64())
    }
    fn i(&self, k: &str) -> Option<i64> {
        self.get(k).and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
    }
    fn is_null(&self, k: &str) -> bool {
        matches!(self.get(k), None | Some(Value::Null))
    }
    fn truthy(&self, k: &str) -> bool {
        truthy(self.get(k).unwrap_or(&Value::Null))
    }
}

pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0).unwrap_or(true),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// `a or b` for optional strings (an empty string is falsy in Python).
pub fn or_str<'a>(a: Option<&'a str>, b: &'a str) -> &'a str {
    match a {
        Some(s) if !s.is_empty() => s,
        _ => b,
    }
}

/// First `n` characters (Python `s[:n]`).
pub fn head(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}
