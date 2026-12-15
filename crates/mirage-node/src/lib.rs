//! Binding Node (napi-rs) do mirage.
//!
//! Uma instância tem o banco em memória e uma sessão própria para `query`. `listen` sobe o
//! protocolo do PostgreSQL sobre esse mesmo banco, com uma sessão por conexão.

use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex, MutexGuard};

use mirage_core::{
    Database, Error, QueryResult, Session, Statement, Value, bind, execute, prepare,
};
use napi_derive::napi;
use serde_json::{Map, Number, json};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

/// Banco em memória exposto ao JavaScript.
#[napi]
pub struct Mirage {
    db: Arc<Mutex<Database>>,
    session: Mutex<Session>,
}

/// Uma sessão sobre o banco de uma instância `Mirage`. Tem `search_path` e demais
/// parâmetros próprios, como uma conexão do protocolo.
#[napi]
pub struct MirageSession {
    db: Arc<Mutex<Database>>,
    session: Mutex<Session>,
}

#[napi]
impl Mirage {
    #[napi(constructor)]
    pub fn new() -> Self {
        Self {
            db: Arc::new(Mutex::new(Database::new())),
            session: Mutex::new(Session::new()),
        }
    }

    /// Executa SQL e devolve o resultado do último comando: `{ rows, fields, rowCount, command }`.
    ///
    /// Sem `params`, aceita vários comandos separados por `;`. Com `params`, a SQL precisa
    /// ter um comando só, e `$1`, `$2`... recebem os valores (número, string, booleano ou null).
    ///
    /// Em caso de erro, lança um `Error` cuja propriedade `code` é o SQLSTATE.
    #[napi]
    pub fn query(
        &self,
        sql: String,
        params: Option<Vec<serde_json::Value>>,
    ) -> Result<serde_json::Value, napi::Error<String>> {
        run_query(&self.db, &self.session, &sql, params, false)
    }

    /// Abre uma sessão nova sobre este banco. Cada sessão tem `search_path` próprio.
    #[napi]
    pub fn session(&self) -> MirageSession {
        MirageSession {
            db: self.db.clone(),
            session: Mutex::new(Session::new()),
        }
    }

    /// Sobe o servidor com o protocolo do PostgreSQL sobre este banco. Devolve o servidor,
    /// com a porta escolhida (`0` pede uma porta livre) e `close()`.
    #[napi]
    pub async fn listen(&self, options: Option<ListenOptions>) -> napi::Result<MirageServer> {
        let options = options.unwrap_or_default();
        let host = options
            .host
            .unwrap_or_else(|| Ipv4Addr::LOCALHOST.to_string());
        let port = options.port.unwrap_or(0);
        let listener = TcpListener::bind((host.as_str(), port))
            .await
            .map_err(|e| napi::Error::from_reason(e.to_string()))?;
        let port = listener
            .local_addr()
            .map_err(|e| napi::Error::from_reason(e.to_string()))?
            .port();
        let db = self.db.clone();
        let handle = tokio::spawn(async move {
            let _ = mirage_pgwire::serve(listener, db).await;
        });
        Ok(MirageServer {
            port,
            handle: Mutex::new(Some(handle)),
        })
    }
}

#[napi]
impl MirageSession {
    /// Igual a `Mirage.query`, mas os `fields` trazem `dataTypeID` e `dataTypeSize`, como
    /// o `pg` devolve. É o que o driver em memória do knex precisa.
    #[napi]
    pub fn query(
        &self,
        sql: String,
        params: Option<Vec<serde_json::Value>>,
    ) -> Result<serde_json::Value, napi::Error<String>> {
        run_query(&self.db, &self.session, &sql, params, true)
    }
}

/// Executa SQL na sessão dada. `oids` inclui os OIDs dos tipos em `fields`.
fn run_query(
    db: &Mutex<Database>,
    session: &Mutex<Session>,
    sql: &str,
    params: Option<Vec<serde_json::Value>>,
    oids: bool,
) -> Result<serde_json::Value, napi::Error<String>> {
    let mut db = lock(db)?;
    let mut session = lock(session)?;
    let result = match params.filter(|p| !p.is_empty()) {
        None => mirage_sql::execute(&mut db, &mut session, sql)
            .map(|results| results.last().cloned().unwrap_or_else(empty_result)),
        Some(values) => run_with_params(&mut db, &mut session, sql, values),
    };
    Ok(to_json(&result.map_err(to_napi)?, oids))
}

impl Default for Mirage {
    fn default() -> Self {
        Self::new()
    }
}

/// Opções de `listen`.
#[napi(object)]
#[derive(Default)]
pub struct ListenOptions {
    /// Endereço para escutar. Padrão: `127.0.0.1`.
    pub host: Option<String>,
    /// Porta. Padrão: `0`, que escolhe uma porta livre.
    pub port: Option<u16>,
}

/// Servidor do protocolo do PostgreSQL em execução.
#[napi]
pub struct MirageServer {
    port: u16,
    handle: Mutex<Option<JoinHandle<()>>>,
}

#[napi]
impl MirageServer {
    /// Porta em que o servidor escuta.
    #[napi(getter)]
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Para de aceitar conexões e encerra as abertas. Chamar de novo não faz nada.
    #[napi]
    pub fn close(&self) {
        if let Ok(mut handle) = self.handle.lock()
            && let Some(task) = handle.take()
        {
            task.abort();
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> Result<MutexGuard<'_, T>, napi::Error<String>> {
    m.lock()
        .map_err(|_| napi::Error::new("XX000".to_owned(), "estado do banco corrompido".to_owned()))
}

fn to_napi(e: Error) -> napi::Error<String> {
    napi::Error::new(e.code().to_owned(), e.message().to_owned())
}

fn empty_result() -> QueryResult {
    QueryResult {
        columns: Vec::new(),
        rows: Vec::new(),
        command_tag: String::new(),
    }
}

/// Um comando com parâmetros: `prepare` e `bind`, como o protocolo estendido faz.
fn run_with_params(
    db: &mut Database,
    session: &mut Session,
    sql: &str,
    params: Vec<serde_json::Value>,
) -> mirage_core::Result<QueryResult> {
    let mut statements = mirage_sql::parse(sql)?;
    if statements.len() != 1 {
        return Err(Error::new(
            "42601",
            "cannot insert multiple commands into a prepared statement",
        ));
    }
    let stmt: Statement = statements.remove(0);
    let prepared = prepare(db, session, stmt, &[])?;
    let values = params
        .iter()
        .map(param_value)
        .collect::<mirage_core::Result<Vec<_>>>()?;
    let bound = bind(&prepared, values)?;
    execute(db, session, bound)
}

/// Valor JavaScript para um parâmetro. Inteiro que cabe em 32 bits é `int4`, outro inteiro
/// é `int8`, o resto dos números é `float8`. O `bind` ajusta ao tipo que o servidor fixou.
fn param_value(v: &serde_json::Value) -> mirage_core::Result<Value> {
    Ok(match v {
        serde_json::Value::Null => Value::Null,
        serde_json::Value::Bool(b) => Value::Bool(*b),
        serde_json::Value::String(s) => Value::Text(s.clone()),
        serde_json::Value::Number(n) => match n.as_i64() {
            Some(i) => match i32::try_from(i) {
                Ok(small) => Value::Int4(small),
                Err(_) => Value::Int8(i),
            },
            None => Value::Float8(n.as_f64().unwrap_or(f64::NAN)),
        },
        _ => {
            return Err(Error::new(
                "0A000",
                "parâmetro deve ser número, texto, booleano ou null",
            ));
        }
    })
}

/// Converte um resultado para JSON. `int8` vai como string (igual ao driver `pg`),
/// `float8` como número, `bool` como booleano e `NULL` como `null`.
fn to_json(result: &QueryResult, oids: bool) -> serde_json::Value {
    let fields: Vec<_> = result
        .columns
        .iter()
        .map(|c| {
            let mut field = json!({ "name": c.name, "type": c.ty.name() });
            if oids {
                let (oid, size) = mirage_pgwire::type_oid(c.ty);
                field["dataTypeID"] = json!(oid);
                field["dataTypeSize"] = json!(size);
            }
            field
        })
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
