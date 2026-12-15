//! Simple Query: SQL em texto, executado comando a comando.

use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use async_trait::async_trait;
use futures::sink::Sink;
use futures::stream;
use mirage_core::{ColumnMeta, DataType, QueryResult, Statement, Value};
use pgwire::api::query::SimpleQueryHandler;
use pgwire::api::results::{DataRowEncoder, FieldFormat, FieldInfo, QueryResponse, Response, Tag};
use pgwire::api::store::PortalStore;
use pgwire::api::{ClientInfo, ClientPortalStore, Type};
use pgwire::error::{ErrorInfo, PgWireError, PgWireResult};
use pgwire::messages::PgWireBackendMessage;
use pgwire::messages::data::DataRow;
use std::fmt::Debug;

use crate::Connection;

#[async_trait]
impl SimpleQueryHandler for Connection {
    async fn do_query<C>(&self, _client: &mut C, query: &str) -> PgWireResult<Vec<Response>>
    where
        C: ClientInfo + ClientPortalStore + Sink<PgWireBackendMessage> + Unpin + Send + Sync,
        C::PortalStore: PortalStore,
        C::Error: Debug,
        PgWireError: From<<C as Sink<PgWireBackendMessage>>::Error>,
    {
        // Como no Postgres, o script inteiro é lido antes; erro de sintaxe não executa nada.
        let plans = match mirage_sql::parse(query) {
            Ok(plans) => plans,
            Err(e) => return Ok(vec![error_response(&e)]),
        };
        let mut out = Vec::with_capacity(plans.len());
        for plan in plans {
            match self.run(plan) {
                Ok(result) => out.push(to_response(result)),
                Err(e) => {
                    // Os comandos anteriores persistem; o primeiro erro encerra a lista.
                    out.push(error_response(&e));
                    break;
                }
            }
        }
        Ok(out)
    }
}

impl Connection {
    /// Executa um comando. Um pânico no core vira `XX000` e não derruba a conexão.
    fn run(&self, plan: Statement) -> Result<QueryResult, mirage_core::Error> {
        let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| {
            let mut db = self.db.lock().unwrap_or_else(|p| p.into_inner());
            let mut session = self.session.lock().unwrap_or_else(|p| p.into_inner());
            mirage_core::execute(&mut db, &mut session, plan)
        }));
        outcome.unwrap_or_else(|_| Err(mirage_core::Error::new("XX000", "erro interno no mirage")))
    }
}

/// Tipo do protocolo e tamanho (`typlen`) de cada tipo do MVP.
fn pg_type(ty: DataType) -> (Type, i16) {
    match ty {
        DataType::Int4 => (Type::INT4, 4),
        DataType::Int8 => (Type::INT8, 8),
        DataType::Float8 => (Type::FLOAT8, 8),
        DataType::Text => (Type::TEXT, -1),
        DataType::Bool => (Type::BOOL, 1),
    }
}

fn field_for(meta: &ColumnMeta) -> FieldInfo {
    let (ty, size) = pg_type(meta.ty);
    FieldInfo::new(meta.name.clone(), None, None, ty, FieldFormat::Text).with_type_size(size)
}

/// Uma linha em texto. `NULL` vai com tamanho -1, como no protocolo.
fn encode_row(fields: &Arc<Vec<FieldInfo>>, row: &[Value]) -> PgWireResult<DataRow> {
    let mut encoder = DataRowEncoder::new(fields.clone());
    for (i, value) in row.iter().enumerate() {
        let text: Option<String> = value.to_text();
        encoder.encode_field_with_type_and_format(
            &text,
            &Type::TEXT,
            FieldFormat::Text,
            fields[i].format_options(),
        )?;
    }
    Ok(encoder.take_row())
}

fn to_response(result: QueryResult) -> Response {
    if result.columns.is_empty() {
        return Response::Execution(execution_tag(&result.command_tag));
    }
    let fields = Arc::new(result.columns.iter().map(field_for).collect::<Vec<_>>());
    let rows: Vec<PgWireResult<DataRow>> = result
        .rows
        .iter()
        .map(|row| encode_row(&fields, row))
        .collect();
    let mut response = QueryResponse::new(fields, stream::iter(rows));
    // O pgwire acrescenta o número de linhas à tag. Então, para SELECT, passa só o nome
    // do comando. Para SHOW a tag vira `SHOW n`, diferença do protocolo (o valor é o mesmo).
    let name = result.command_tag.split(' ').next().unwrap_or_default();
    response.set_command_tag(name);
    Response::Query(response)
}

/// `INSERT 0 n` vira a tag com OID 0 e n linhas, como o protocolo espera.
fn execution_tag(command_tag: &str) -> Tag {
    match command_tag
        .strip_prefix("INSERT 0 ")
        .and_then(|n| n.parse().ok())
    {
        Some(n) => Tag::new("INSERT").with_oid(0).with_rows(n),
        None => Tag::new(command_tag),
    }
}

fn error_response(e: &mirage_core::Error) -> Response {
    Response::Error(Box::new(ErrorInfo::new(
        "ERROR".to_owned(),
        e.code().to_owned(),
        e.message().to_owned(),
    )))
}
