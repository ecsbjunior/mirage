//! Protocolo estendido: Parse, Describe, Bind e Execute, com parâmetros `$n`.
//!
//! A preparação (`prepare` + `describe`) roda no Parse. Assim um tabela inexistente
//! falha no Parse, como no Postgres, e o Describe só lê o que já foi calculado.

use std::fmt::Debug;
use std::sync::Arc;

use async_trait::async_trait;
use futures::sink::Sink;
use mirage_core::{ColumnMeta, DataType, Error, Prepared, Value, bind, describe, prepare};
use pgwire::api::portal::{Format, Portal};
use pgwire::api::query::ExtendedQueryHandler;
use pgwire::api::results::{FieldFormat, FieldInfo, Response};
use pgwire::api::stmt::QueryParser;
use pgwire::api::store::PortalStore;
use pgwire::api::{ClientInfo, ClientPortalStore, Type};
use pgwire::error::{ErrorInfo, PgWireError, PgWireResult};
use pgwire::messages::PgWireBackendMessage;

use crate::Connection;
use crate::valores::{data_type_of, field_info, pg_type, to_response, user_error};

/// Instrução preparada: a árvore já checada e as colunas de saída.
#[derive(Clone)]
pub struct Stmt {
    prepared: Prepared,
    columns: Vec<ColumnMeta>,
}

#[async_trait]
impl QueryParser for Connection {
    type Statement = Stmt;

    async fn parse_sql<C>(
        &self,
        _client: &C,
        sql: &str,
        types: &[Option<Type>],
    ) -> PgWireResult<Option<Stmt>>
    where
        C: ClientInfo + Unpin + Send + Sync,
    {
        let mut statements = mirage_sql::parse(sql).map_err(|e| user_error(&e))?;
        let stmt = match statements.len() {
            0 => return Ok(None),
            1 => statements.remove(0),
            _ => {
                return Err(user_error(&Error::new(
                    "42601",
                    "cannot insert multiple commands into a prepared statement",
                )));
            }
        };
        let declared = declared_types(types).map_err(|e| user_error(&e))?;

        let db = self.lock_db();
        let session = self.lock_session();
        let prepared = prepare(&db, &session, stmt, &declared).map_err(|e| user_error(&e))?;
        // Descreve com valores de exemplo do tipo certo, para `$n` na projeção ter tipo.
        let sample =
            bind(&prepared, sample_values(&prepared.param_types)).map_err(|e| user_error(&e))?;
        let columns = describe(&db, &session, &sample).map_err(|e| user_error(&e))?;
        Ok(Some(Stmt { prepared, columns }))
    }

    fn get_parameter_types(&self, stmt: &Stmt) -> PgWireResult<Vec<Type>> {
        Ok(stmt
            .prepared
            .param_types
            .iter()
            .map(|ty| pg_type(*ty).0)
            .collect())
    }

    fn get_result_schema(
        &self,
        stmt: &Stmt,
        format: Option<&Format>,
    ) -> PgWireResult<Vec<FieldInfo>> {
        Ok(stmt
            .columns
            .iter()
            .enumerate()
            .map(|(i, meta)| {
                let format = format.map_or(FieldFormat::Text, |f| f.format_for(i));
                field_info(meta, format)
            })
            .collect())
    }
}

#[async_trait]
impl ExtendedQueryHandler for Connection {
    type Statement = Stmt;
    type QueryParser = Connection;

    fn query_parser(&self) -> Arc<Connection> {
        Arc::new(self.clone())
    }

    async fn do_query<C>(
        &self,
        _client: &mut C,
        portal: &Portal<Stmt>,
        _max_rows: usize,
    ) -> PgWireResult<Response>
    where
        C: ClientInfo + ClientPortalStore + Sink<PgWireBackendMessage> + Unpin + Send + Sync,
        C::PortalStore: PortalStore<Statement = Stmt>,
        C::Error: Debug,
        PgWireError: From<<C as Sink<PgWireBackendMessage>>::Error>,
    {
        let prepared = &portal.statement.statement.prepared;
        let mut values = Vec::with_capacity(prepared.param_types.len());
        for (idx, ty) in prepared.param_types.iter().enumerate() {
            values.push(decode_param(portal, idx, *ty)?);
        }
        let plan = bind(prepared, values).map_err(|e| user_error(&e))?;
        let result = self.run(plan).map_err(|e| user_error(&e))?;
        Ok(to_response(result, |i| {
            portal.result_column_format.format_for(i)
        }))
    }
}

/// Tipos declarados no Parse. OID 0 (`UNKNOWN`) significa "deixa o servidor decidir".
fn declared_types(types: &[Option<Type>]) -> Result<Vec<Option<DataType>>, Error> {
    types
        .iter()
        .map(|oid| match oid {
            None => Ok(None),
            Some(oid) if *oid == Type::UNKNOWN => Ok(None),
            Some(oid) => data_type_of(oid).map(Some).ok_or_else(|| {
                Error::new(
                    "0A000",
                    format!("tipo de parâmetro não suportado: {}", oid.name()),
                )
            }),
        })
        .collect()
}

/// Valores de exemplo de cada tipo, usados só para descrever a consulta.
fn sample_values(types: &[DataType]) -> Vec<Value> {
    types
        .iter()
        .map(|ty| match ty {
            DataType::Int2 | DataType::Int4 => Value::Int4(0),
            DataType::Int8 => Value::Int8(0),
            DataType::Float8 => Value::Float8(0.0),
            DataType::Text => Value::Text(String::new()),
            DataType::Bool => Value::Bool(false),
            DataType::Timestamp => Value::Timestamp(0),
            DataType::TimestampTz => Value::TimestampTz(0),
            DataType::Uuid => Value::Uuid([0; 16]),
            DataType::Jsonb => Value::Text("null".to_owned()),
            DataType::Numeric => Value::Numeric(0),
        })
        .collect()
}

/// Decodifica o parâmetro `idx` do Bind pelo tipo que o servidor fixou.
/// O formato (texto ou binário) vem do Bind.
fn decode_param(portal: &Portal<Stmt>, idx: usize, ty: DataType) -> PgWireResult<Value> {
    let pg = pg_type(ty).0;
    let decoded = match ty {
        DataType::Int4 => portal
            .parameter::<i32>(idx, &pg)
            .map(|v| v.map_or(Value::Null, Value::Int4)),
        DataType::Int2 => {
            if portal.parameter_format.is_binary(idx) {
                portal
                    .parameter::<i16>(idx, &pg)
                    .map(|v| v.map_or(Value::Null, |n| Value::Int4(i32::from(n))))
            } else {
                match portal.parameter::<String>(idx, &Type::TEXT)? {
                    None => Ok(Value::Null),
                    Some(s) => {
                        return Value::from_text(ty, &s).map_err(|e| user_error(&e));
                    }
                }
            }
        }
        DataType::Int8 => portal
            .parameter::<i64>(idx, &pg)
            .map(|v| v.map_or(Value::Null, Value::Int8)),
        DataType::Float8 => portal
            .parameter::<f64>(idx, &pg)
            .map(|v| v.map_or(Value::Null, Value::Float8)),
        DataType::Text => portal
            .parameter::<String>(idx, &pg)
            .map(|v| v.map_or(Value::Null, Value::Text)),
        DataType::Bool => portal
            .parameter::<bool>(idx, &pg)
            .map(|v| v.map_or(Value::Null, Value::Bool)),
        // Binário do jsonb: um byte de versão (1) e o texto. Texto: o mesmo que a coluna aceitaria.
        DataType::Jsonb => {
            if portal.parameter_format.is_binary(idx) {
                match portal.parameter::<Vec<u8>>(idx, &Type::BYTEA)? {
                    None => Ok(Value::Null),
                    Some(bytes) => match bytes.split_first() {
                        Some((1, resto)) => match std::str::from_utf8(resto) {
                            Ok(s) => return Value::from_text(ty, s).map_err(|e| user_error(&e)),
                            Err(_) => Err(user_error(&Error::new(
                                mirage_core::error::sqlstate::INVALID_TEXT_REPRESENTATION,
                                "invalid binary jsonb",
                            ))),
                        },
                        _ => Err(user_error(&Error::new(
                            mirage_core::error::sqlstate::INVALID_TEXT_REPRESENTATION,
                            "unsupported jsonb binary version",
                        ))),
                    },
                }
            } else {
                match portal.parameter::<String>(idx, &Type::TEXT)? {
                    None => Ok(Value::Null),
                    Some(s) => return Value::from_text(ty, &s).map_err(|e| user_error(&e)),
                }
            }
        }
        // Binário do uuid: 16 bytes. Texto: o mesmo que a coluna aceitaria.
        DataType::Uuid => {
            if portal.parameter_format.is_binary(idx) {
                portal
                    .parameter::<Vec<u8>>(idx, &Type::BYTEA)
                    .and_then(|v| match v {
                        None => Ok(Value::Null),
                        Some(bytes) => <[u8; 16]>::try_from(bytes.as_slice())
                            .map(Value::Uuid)
                            .map_err(|_| {
                                user_error(&Error::new(
                                    mirage_core::error::sqlstate::INVALID_TEXT_REPRESENTATION,
                                    "invalid binary uuid",
                                ))
                            }),
                    })
            } else {
                match portal.parameter::<String>(idx, &Type::TEXT)? {
                    None => Ok(Value::Null),
                    Some(s) => {
                        return Value::from_text(ty, &s).map_err(|e| user_error(&e));
                    }
                }
            }
        }
        // `numeric` só chega como texto. Nenhum parâmetro é inferido com esse tipo hoje.
        DataType::Numeric => {
            if portal.parameter_format.is_binary(idx) {
                return Err(user_error(&Error::new(
                    mirage_core::error::sqlstate::FEATURE_NOT_SUPPORTED,
                    "parâmetro numeric em binário não suportado",
                )));
            }
            match portal.parameter::<String>(idx, &Type::TEXT)? {
                None => Ok(Value::Null),
                Some(s) => return Value::from_text(ty, &s).map_err(|e| user_error(&e)),
            }
        }
        // Binário: microssegundos desde 2000-01-01. Texto: o mesmo que a coluna aceitaria.
        DataType::Timestamp | DataType::TimestampTz => {
            if portal.parameter_format.is_binary(idx) {
                portal.parameter::<i64>(idx, &Type::INT8).map(|v| {
                    v.map_or(Value::Null, |us| {
                        let us = us + mirage_core::datetime::EPOCA_POSTGRES_US;
                        if ty == DataType::TimestampTz {
                            Value::TimestampTz(us)
                        } else {
                            Value::Timestamp(us)
                        }
                    })
                })
            } else {
                match portal.parameter::<String>(idx, &Type::TEXT)? {
                    None => Ok(Value::Null),
                    Some(s) => {
                        return Value::from_text(ty, &s).map_err(|e| user_error(&e));
                    }
                }
            }
        }
    };
    // Como no Postgres: texto inválido é 22P02; binário com tamanho ou formato errado é 22P03.
    let code = if portal.parameter_format.is_binary(idx) {
        "22P03"
    } else {
        "22P02"
    };
    decoded.map_err(|e| {
        PgWireError::UserError(Box::new(ErrorInfo::new(
            "ERROR".to_owned(),
            code.to_owned(),
            format!("parâmetro ${} inválido: {e}", idx + 1),
        )))
    })
}
