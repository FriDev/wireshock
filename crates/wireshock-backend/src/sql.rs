//! SQL helpers on top of the platform traits: bind-value conversion, the
//! `p![]` macro and typed row decoding (rows are mapped by column name, so
//! plain `#[derive(Deserialize)]` structs work on D1, DO SQL and rusqlite).

use serde::de::DeserializeOwned;

use crate::platform::{JsonRow, SqlResult, SqlValue as V};

/// Conversion into SQL bind values (bools as 0/1, unsigned widened).
pub trait IntoSql {
    fn sql(self) -> V;
}
impl IntoSql for i64 {
    fn sql(self) -> V {
        V::Integer(self)
    }
}
impl IntoSql for i32 {
    fn sql(self) -> V {
        V::Integer(self as i64)
    }
}
impl IntoSql for u32 {
    fn sql(self) -> V {
        V::Integer(self as i64)
    }
}
impl IntoSql for u64 {
    fn sql(self) -> V {
        V::Integer(self.min(i64::MAX as u64) as i64)
    }
}
impl IntoSql for usize {
    fn sql(self) -> V {
        V::Integer(self as i64)
    }
}
impl IntoSql for bool {
    fn sql(self) -> V {
        V::Integer(self as i64)
    }
}
impl IntoSql for &str {
    fn sql(self) -> V {
        V::Text(self.to_string())
    }
}
impl IntoSql for String {
    fn sql(self) -> V {
        V::Text(self)
    }
}
impl IntoSql for &String {
    fn sql(self) -> V {
        V::Text(self.clone())
    }
}
impl<T: IntoSql> IntoSql for Option<T> {
    fn sql(self) -> V {
        match self {
            Some(v) => v.sql(),
            None => V::Null,
        }
    }
}

/// Build a `Vec<SqlValue>` of bind parameters.
#[macro_export]
macro_rules! p {
    () => { Vec::<$crate::platform::SqlValue>::new() };
    ($($x:expr),+ $(,)?) => { vec![$($crate::sql::IntoSql::sql($x)),+] };
}

/// JS-backed SQL (D1 / DO) may hand integers back as floats (`5.0`);
/// integral floats are normalised so `i64` fields deserialize.
fn normalize(v: serde_json::Value) -> serde_json::Value {
    match v {
        serde_json::Value::Number(n) if n.is_f64() => match n.as_f64() {
            Some(f) if f.fract() == 0.0 && f.abs() < 9.007_199_254_740_992e15 => serde_json::Value::from(f as i64),
            _ => serde_json::Value::Number(n),
        },
        other => other,
    }
}

pub fn decode<T: DeserializeOwned>(row: JsonRow) -> SqlResult<T> {
    let obj: JsonRow = row.into_iter().map(|(k, v)| (k, normalize(v))).collect();
    Ok(serde_json::from_value(serde_json::Value::Object(obj))?)
}

pub fn decode_all<T: DeserializeOwned>(rows: Vec<JsonRow>) -> SqlResult<Vec<T>> {
    rows.into_iter().map(decode).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(serde::Deserialize, Debug, PartialEq)]
    struct R {
        id: i64,
        name: Option<String>,
    }

    #[test]
    fn integral_floats_decode_as_ints() {
        let mut row = JsonRow::new();
        row.insert("id".into(), serde_json::json!(5.0));
        row.insert("name".into(), serde_json::Value::Null);
        assert_eq!(decode::<R>(row).unwrap(), R { id: 5, name: None });
        assert_eq!(p![1i64, "a", None::<String>, true], vec![V::Integer(1), V::Text("a".into()), V::Null, V::Integer(1)]);
    }
}
