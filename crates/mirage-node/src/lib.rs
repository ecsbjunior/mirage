//! Binding Node (napi-rs) do mirage.

use std::sync::Mutex;

use mirage_core::{Database, QueryResult, Session, Value};
use napi_derive::napi;
use serde_json::{Map, Number, json};

/// Banco em memória exposto ao JavaScript.
#[napi]
pub struct Mirage {
    state: Mutex<(Database, Session)>,
}

#[napi]
impl Mirage {
    #[napi(constructor)]
    pub fn new() -> Self {
        Self {
            state: Mutex::new((Database::new(), Session::new())),
        }
    }

    /// Executa um ou mais comandos SQL separados por `;`.
    /// Retorna o resultado do último comando: `{ rows, fields, rowCount, command }`.
    ///
    /// Em caso de erro, lança um `Error` cuja propriedade `code` é o SQLSTATE.
    #[napi]
    pub fn query(&self, sql: String) -> Result<serde_json::Value, napi::Error<String>> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| napi::Error::new("XX000".to_owned(), "estado do banco corrompido"))?;
        let (db, session) = &mut *state;
        let results = mirage_sql::execute(db, session, &sql)
            .map_err(|e| napi::Error::new(e.code().to_owned(), e.message().to_owned()))?;
        let last = results.last().cloned().unwrap_or_else(|| QueryResult {
            columns: Vec::new(),
            rows: Vec::new(),
            command_tag: String::new(),
        });
        Ok(to_json(&last))
    }
}

impl Default for Mirage {
    fn default() -> Self {
        Self::new()
    }
}

/// Converte um resultado para JSON. `int8` vai como string (igual ao driver `pg`),
/// `float8` como número, `bool` como booleano e `NULL` como `null`.
fn to_json(result: &QueryResult) -> serde_json::Value {
    let fields: Vec<_> = result
        .columns
        .iter()
        .map(|c| json!({ "name": c.name, "type": c.ty.name() }))
        .collect();
    let rows: Vec<_> = result
        .rows
        .iter()
        .map(|row| {
            let mut obj = Map::new();
            for (meta, value) in result.columns.iter().zip(row) {
                obj.insert(meta.name.clone(), value_json(value));
            }
            serde_json::Value::Object(obj)
        })
        .collect();
    json!({
        "rows": rows,
        "fields": fields,
        "rowCount": result.rows.len(),
        "command": result.command_tag,
    })
}

fn value_json(v: &Value) -> serde_json::Value {
    match v {
        Value::Null => serde_json::Value::Null,
        Value::Int4(n) => json!(n),
        Value::Int8(n) => json!(n.to_string()),
        Value::Float8(n) => {
            Number::from_f64(*n).map_or(serde_json::Value::Null, serde_json::Value::Number)
        }
        Value::Text(s) => json!(s),
        Value::Bool(b) => json!(b),
    }
}
