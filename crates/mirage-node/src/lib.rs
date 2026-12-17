//! Binding Node (napi-rs) do mirage.
//!
//! Uma instância tem o banco em memória e uma sessão própria para `query`. `listen` sobe o
//! protocolo do PostgreSQL sobre esse mesmo banco, com uma sessão por conexão.

use std::fmt::Write as _;
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex, MutexGuard};

use mirage_core::{
    Database, Error, QueryResult, Session, Statement, Value, bind, execute, prepare,
};
use napi_derive::napi;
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
    /// Mesmo resultado de `query`, como texto JSON. O pacote converte no `index.js`; ver
    /// `docs/PLANO-BENCH.md` e a seção de desempenho do README.
    #[napi]
    pub fn query_json(
        &self,
        sql: String,
        params: Option<Vec<serde_json::Value>>,
    ) -> Result<String, napi::Error<String>> {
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
    pub fn query_json(
        &self,
        sql: String,
        params: Option<Vec<serde_json::Value>>,
    ) -> Result<String, napi::Error<String>> {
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
) -> Result<String, napi::Error<String>> {
    let mut db = lock(db)?;
    let mut session = lock(session)?;
    let result = match params.filter(|p| !p.is_empty()) {
        None => mirage_sql::execute(&mut db, &mut session, sql)
            .map(|results| results.last().cloned().unwrap_or_else(empty_result)),
        Some(values) => run_with_params(&mut db, &mut session, sql, values),
    };
    Ok(to_json_text(&result.map_err(to_napi)?, oids))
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

/// Escreve o resultado como texto JSON, direto no buffer: sem montar uma árvore intermediária.
/// `int8` vai como string (igual ao driver `pg`), `float8` como número (`NaN` e infinitos
/// viram `null`), `bool` como booleano e `NULL` como `null`. Colunas com o mesmo nome: o
/// último valor vence, como no `JSON.parse` e no objeto que o `query` monta.
fn to_json_text(result: &QueryResult, oids: bool) -> String {
    let celulas: usize = result.rows.iter().map(|r| r.len()).sum();
    let mut out = String::with_capacity(64 + celulas * 24);
    out.push_str("{\"rows\":[");
    for (i, row) in result.rows.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push('{');
        for (j, (meta, value)) in result.columns.iter().zip(row).enumerate() {
            if j > 0 {
                out.push(',');
            }
            push_json_str(&mut out, &meta.name);
            out.push(':');
            push_value(&mut out, value);
        }
        out.push('}');
    }
    out.push_str("],\"fields\":[");
    for (i, c) in result.columns.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str("{\"name\":");
        push_json_str(&mut out, &c.name);
        out.push_str(",\"type\":");
        push_json_str(&mut out, c.ty.name());
        if oids {
            let (oid, size) = mirage_pgwire::type_oid(c.ty);
            let _ = write!(out, ",\"dataTypeID\":{oid},\"dataTypeSize\":{size}");
        }
        out.push('}');
    }
    let _ = write!(out, "],\"rowCount\":{},\"command\":", row_count(result));
    push_json_str(&mut out, &result.command_tag);
    out.push('}');
    out
}

/// Linhas afetadas, como o `pg` conta: num INSERT, UPDATE ou DELETE, é o número da tag
/// (`INSERT 0 2` tem 2); nos demais comandos, são as linhas devolvidas.
fn row_count(result: &QueryResult) -> usize {
    let mut palavras = result.command_tag.split_whitespace();
    match palavras.next() {
        Some("INSERT" | "UPDATE" | "DELETE") => {
            palavras.last().and_then(|n| n.parse().ok()).unwrap_or(0)
        }
        _ => result.rows.len(),
    }
}

/// Escreve uma string JSON entre aspas. Escapa o que a especificação exige: aspas, barra
/// invertida e controles abaixo de U+0020. O resto (inclusive UTF-8) vai direto.
fn push_json_str(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Escreve um valor de célula como JSON.
fn push_value(out: &mut String, v: &Value) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Int4(n) => {
            let _ = write!(out, "{n}");
        }
        Value::Int8(n) => push_json_str(out, &n.to_string()),
        // `numeric` vai como string, como o pg devolve.
        Value::Numeric(n) => push_json_str(out, &n.to_string()),
        Value::Float8(n) if n.is_finite() => {
            let _ = write!(out, "{n}");
        }
        Value::Float8(_) => out.push_str("null"),
        Value::Text(s) => push_json_str(out, s),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        // Datas vão como texto do Postgres; o shim do knex converte para Date.
        // Datas e uuid vão como texto do Postgres; o shim do knex converte as datas para Date.
        Value::Timestamp(_) | Value::TimestampTz(_) | Value::Uuid(_) => {
            push_json_str(out, &v.to_text().unwrap_or_default());
        }
    }
}
