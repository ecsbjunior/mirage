//! Conversões entre os tipos do mirage e os do protocolo do PostgreSQL.
//! Usadas pelo Simple Query e pelo protocolo estendido.

use std::sync::Arc;

use futures::stream;
use mirage_core::{ColumnMeta, DataType, QueryResult, Value};
use pgwire::api::Type;
use pgwire::api::results::{DataRowEncoder, FieldFormat, FieldInfo, QueryResponse, Response, Tag};
use pgwire::error::{ErrorInfo, PgWireError, PgWireResult};
use pgwire::messages::data::DataRow;

/// OID do protocolo e tamanho (`typlen`) de cada tipo do MVP.
pub fn pg_type(ty: DataType) -> (Type, i16) {
    match ty {
        DataType::Int2 => (Type::INT2, 2),
        DataType::Int4 => (Type::INT4, 4),
        DataType::Int8 => (Type::INT8, 8),
        DataType::Float8 => (Type::FLOAT8, 8),
        DataType::Text => (Type::TEXT, -1),
        DataType::Bool => (Type::BOOL, 1),
        DataType::Timestamp => (Type::TIMESTAMP, 8),
        DataType::TimestampTz => (Type::TIMESTAMPTZ, 8),
        DataType::Uuid => (Type::UUID, 16),
        DataType::Jsonb => (Type::JSONB, -1),
        DataType::Numeric => (Type::NUMERIC, -1),
    }
}

/// Binário do `numeric` do Postgres para um inteiro: `ndigits`, `weight`, `sign`, `dscale` e os
/// grupos de 4 dígitos decimais, do mais significativo. Grupos finais zerados não são enviados.
pub fn numeric_binario(n: i128) -> Vec<u8> {
    let sinal: u16 = if n < 0 { 0x4000 } else { 0 };
    let mut resto = n.unsigned_abs();
    let mut grupos: Vec<u16> = Vec::new();
    while resto > 0 {
        grupos.push((resto % 10_000) as u16);
        resto /= 10_000;
    }
    grupos.reverse();
    let peso = grupos.len().saturating_sub(1) as i16;
    while grupos.last() == Some(&0) {
        grupos.pop();
    }
    let mut out = Vec::with_capacity(8 + 2 * grupos.len());
    out.extend_from_slice(&(grupos.len() as i16).to_be_bytes());
    out.extend_from_slice(&peso.to_be_bytes());
    out.extend_from_slice(&sinal.to_be_bytes());
    out.extend_from_slice(&0i16.to_be_bytes());
    for g in grupos {
        out.extend_from_slice(&(g as i16).to_be_bytes());
    }
    out
}

/// Tipo do mirage para um OID do protocolo. `None` quando não é um tipo do MVP.
pub fn data_type_of(oid: &Type) -> Option<DataType> {
    [
        DataType::Int2,
        DataType::Int4,
        DataType::Int8,
        DataType::Float8,
        DataType::Text,
        DataType::Bool,
        DataType::Timestamp,
        DataType::TimestampTz,
        DataType::Uuid,
        DataType::Jsonb,
    ]
    .into_iter()
    .find(|ty| pg_type(*ty).0 == *oid)
}

/// Descrição de uma coluna para o `RowDescription`.
pub fn field_info(meta: &ColumnMeta, format: FieldFormat) -> FieldInfo {
    let (ty, size) = pg_type(meta.ty);
    FieldInfo::new(meta.name.clone(), None, None, ty, format).with_type_size(size)
}

/// Uma linha. Cada campo sai no formato da sua coluna (texto ou binário).
pub fn encode_row(fields: &Arc<Vec<FieldInfo>>, row: &[Value]) -> PgWireResult<DataRow> {
    let mut encoder = DataRowEncoder::new(fields.clone());
    for (field, value) in fields.iter().zip(row) {
        match field.format() {
            FieldFormat::Text => {
                let text: Option<String> = value.to_text();
                encoder.encode_field_with_type_and_format(
                    &text,
                    &Type::TEXT,
                    FieldFormat::Text,
                    field.format_options(),
                )?;
            }
            FieldFormat::Binary => encode_binary(&mut encoder, field, value)?,
        }
    }
    Ok(encoder.take_row())
}

/// Valor tipado em binário. `NULL` vai como `None` do tipo da coluna.
fn encode_binary(
    encoder: &mut DataRowEncoder,
    field: &FieldInfo,
    value: &Value,
) -> PgWireResult<()> {
    let (ty, opts) = (field.datatype(), field.format_options());
    let bin = FieldFormat::Binary;
    match value {
        Value::Null => encoder.encode_field_with_type_and_format(&None::<i32>, ty, bin, opts),
        Value::Int4(v) if *ty == Type::INT2 => {
            encoder.encode_field_with_type_and_format(&Some(*v as i16), ty, bin, opts)
        }
        Value::Int4(v) => encoder.encode_field_with_type_and_format(&Some(*v), ty, bin, opts),
        Value::Int8(v) => encoder.encode_field_with_type_and_format(&Some(*v), ty, bin, opts),
        Value::Numeric(v) => {
            encoder.encode_field_with_type_and_format(&Some(numeric_binario(*v)), ty, bin, opts)
        }
        Value::Float8(v) => encoder.encode_field_with_type_and_format(&Some(*v), ty, bin, opts),
        // Binário do jsonb: um byte de versão (1) seguido do texto.
        Value::Text(v) if *ty == Type::JSONB => {
            let mut bytes = vec![1u8];
            bytes.extend_from_slice(v.as_bytes());
            encoder.encode_field_with_type_and_format(&Some(bytes), ty, bin, opts)
        }
        Value::Text(v) => {
            encoder.encode_field_with_type_and_format(&Some(v.clone()), ty, bin, opts)
        }
        Value::Bool(v) => encoder.encode_field_with_type_and_format(&Some(*v), ty, bin, opts),
        // Binário do Postgres: microssegundos desde 2000-01-01.
        Value::Timestamp(us) | Value::TimestampTz(us) => encoder.encode_field_with_type_and_format(
            &Some(*us - mirage_core::datetime::EPOCA_POSTGRES_US),
            ty,
            bin,
            opts,
        ),
        // Binário do uuid: os 16 bytes, na ordem em que aparecem no texto.
        Value::Uuid(b) => {
            encoder.encode_field_with_type_and_format(&Some(b.to_vec()), ty, bin, opts)
        }
    }
}

/// Resposta de um comando. `format_of` diz o formato de cada coluna.
pub fn to_response(result: QueryResult, format_of: impl Fn(usize) -> FieldFormat) -> Response {
    // BEGIN, COMMIT e ROLLBACK mudam o estado da transação, que o pgwire usa no
    // ReadyForQuery (`I`, `T` ou `E`). Por isso não são respostas de execução comum.
    match result.command_tag.as_str() {
        "BEGIN" => return Response::TransactionStart(Tag::new("BEGIN")),
        "COMMIT" => return Response::TransactionEnd(Tag::new("COMMIT")),
        "ROLLBACK" => return Response::TransactionEnd(Tag::new("ROLLBACK")),
        _ => {}
    }
    if result.columns.is_empty() {
        return Response::Execution(execution_tag(&result.command_tag));
    }
    let fields = Arc::new(
        result
            .columns
            .iter()
            .enumerate()
            .map(|(i, meta)| field_info(meta, format_of(i)))
            .collect::<Vec<_>>(),
    );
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

/// `INSERT 0 n` vira a tag com OID 0 e n linhas, como o protocolo espera. `UPDATE n` e `DELETE n`
/// levam as linhas afetadas.
fn execution_tag(command_tag: &str) -> Tag {
    if let Some(n) = command_tag
        .strip_prefix("INSERT 0 ")
        .and_then(|n| n.parse::<usize>().ok())
    {
        return Tag::new("INSERT").with_oid(0).with_rows(n);
    }
    // `UPDATE n` e `DELETE n`: a tag do protocolo leva o número de linhas afetadas.
    for nome in ["UPDATE", "DELETE"] {
        if let Some(n) = command_tag
            .strip_prefix(nome)
            .and_then(|r| r.strip_prefix(' '))
            .and_then(|n| n.parse::<usize>().ok())
        {
            return Tag::new(nome).with_rows(n);
        }
    }
    Tag::new(command_tag)
}

/// Erro de SQL. Severidade `ERROR`: a conexão continua.
pub fn user_error(e: &mirage_core::Error) -> PgWireError {
    PgWireError::UserError(Box::new(error_info(e)))
}

pub fn error_response(e: &mirage_core::Error) -> Response {
    Response::Error(Box::new(error_info(e)))
}

fn error_info(e: &mirage_core::Error) -> ErrorInfo {
    ErrorInfo::new(
        "ERROR".to_owned(),
        e.code().to_owned(),
        e.message().to_owned(),
    )
}
