use std::cmp::Ordering;

use crate::error::{Error, Result, sqlstate};

/// Tipos SQL suportados no MVP.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataType {
    /// `smallint`. Os valores ficam em `Value::Int4`; a faixa é checada na atribuição.
    Int2,
    Int4,
    Int8,
    Float8,
    Text,
    Bool,
    /// `timestamp without time zone`.
    Timestamp,
    /// `timestamp with time zone`. Guardado em UTC; a sessão é sempre UTC.
    TimestampTz,
    /// `uuid`: 16 bytes, comparados byte a byte, como o Postgres.
    Uuid,
    /// `jsonb`: guardado como texto canônico (ver `jsonb.rs`).
    Jsonb,
    /// `numeric` sem escala: só inteiros, em `i128`. É o tipo do resultado de `sum(bigint)`.
    Numeric,
}

impl DataType {
    /// Nome do tipo como o Postgres exibe.
    pub fn name(self) -> &'static str {
        match self {
            DataType::Int2 => "smallint",
            DataType::Int4 => "integer",
            DataType::Int8 => "bigint",
            DataType::Float8 => "double precision",
            DataType::Text => "text",
            DataType::Bool => "boolean",
            DataType::Timestamp => "timestamp without time zone",
            DataType::TimestampTz => "timestamp with time zone",
            DataType::Uuid => "uuid",
            DataType::Jsonb => "jsonb",
            DataType::Numeric => "numeric",
        }
    }
}

/// Valor de uma célula. `Null` é o único valor sem tipo.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Int4(i32),
    Int8(i64),
    Float8(f64),
    Text(String),
    Bool(bool),
    /// Microssegundos desde 1970-01-01 UTC, como `timestamp`.
    Timestamp(i64),
    /// Microssegundos desde 1970-01-01 UTC, como `timestamptz`.
    TimestampTz(i64),
    /// Os 16 bytes do `uuid`.
    Uuid([u8; 16]),
    /// `numeric` inteiro (ver `DataType::Numeric`).
    Numeric(i128),
}

impl Value {
    pub fn data_type(&self) -> Option<DataType> {
        match self {
            Value::Null => None,
            Value::Int4(_) => Some(DataType::Int4),
            Value::Int8(_) => Some(DataType::Int8),
            Value::Float8(_) => Some(DataType::Float8),
            Value::Text(_) => Some(DataType::Text),
            Value::Bool(_) => Some(DataType::Bool),
            Value::Timestamp(_) => Some(DataType::Timestamp),
            Value::TimestampTz(_) => Some(DataType::TimestampTz),
            Value::Uuid(_) => Some(DataType::Uuid),
            Value::Numeric(_) => Some(DataType::Numeric),
        }
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    /// Converte o valor num cast explícito (`::` ou `CAST`). Como no PG, float vai para inteiro
    /// arredondando (metade para o par), e booleano vai para inteiro e volta. O resto
    /// segue a regra de atribuição de `coerce_to`.
    pub fn cast_to(self, ty: DataType) -> Result<Value> {
        match (&self, ty) {
            (Value::Float8(f), DataType::Int2 | DataType::Int4 | DataType::Int8) => {
                // float8 arredonda metade para o par, como no PostgreSQL (2.5 vira 2, 3.5 vira 4).
                let r = f.round_ties_even();
                // Fora da faixa de bigint, ou NaN/infinito: o erro é o do tipo de destino.
                if !r.is_finite() || r < -9.223_372_036_854_776e18 || r >= 9.223_372_036_854_776e18
                {
                    let msg = match ty {
                        DataType::Int2 => "smallint out of range",
                        DataType::Int4 => "integer out of range",
                        _ => "bigint out of range",
                    };
                    return Err(Error::new(sqlstate::NUMERIC_VALUE_OUT_OF_RANGE, msg));
                }
                Value::Int8(r as i64).coerce_to(ty)
            }
            (Value::Bool(b), DataType::Int4) => Ok(Value::Int4(i32::from(*b))),
            (Value::Bool(b), DataType::Int8) => Ok(Value::Int8(i64::from(*b))),
            (Value::Int4(v), DataType::Bool) => Ok(Value::Bool(*v != 0)),
            (Value::Int8(v), DataType::Bool) => Ok(Value::Bool(*v != 0)),
            _ => self.coerce_to(ty),
        }
    }

    /// Converte o valor para o tipo de uma coluna, como em uma atribuição (`INSERT`).
    pub fn coerce_to(self, ty: DataType) -> Result<Value> {
        if self.is_null() {
            return Ok(Value::Null);
        }
        match (self, ty) {
            (v @ Value::Int4(_), DataType::Int4) => Ok(v),
            (Value::Int4(v), DataType::Int2) => small(i64::from(v)),
            (Value::Int8(v), DataType::Int2) => small(v),
            (Value::Text(s), DataType::Int2) => parse_text(&s, DataType::Int2).and_then(small),
            (Value::Int4(v), DataType::Int8) => Ok(Value::Int8(i64::from(v))),
            (Value::Int4(v), DataType::Float8) => Ok(Value::Float8(f64::from(v))),

            (v @ Value::Int8(_), DataType::Int8) => Ok(v),
            (Value::Int8(v), DataType::Int4) => i32::try_from(v).map(Value::Int4).map_err(|_| {
                Error::new(sqlstate::NUMERIC_VALUE_OUT_OF_RANGE, "integer out of range")
            }),
            (Value::Int8(v), DataType::Float8) => Ok(Value::Float8(v as f64)),

            (v @ Value::Float8(_), DataType::Float8) => Ok(v),

            (v @ Value::Text(_), DataType::Text) => Ok(v),
            (v @ Value::Bool(_), DataType::Bool) => Ok(v),

            (v @ Value::Uuid(_), DataType::Uuid) => Ok(v),

            (Value::Numeric(n), DataType::Numeric) => Ok(Value::Numeric(n)),
            (Value::Numeric(n), DataType::Int8) => {
                i64::try_from(n).map(Value::Int8).map_err(|_| {
                    Error::new(sqlstate::NUMERIC_VALUE_OUT_OF_RANGE, "bigint out of range")
                })
            }
            (Value::Numeric(n), DataType::Int4) => i32::try_from(n)
                .map(Value::Int4)
                .map_err(|_| out_of_range()),
            (Value::Numeric(n), DataType::Float8) => Ok(Value::Float8(n as f64)),
            (Value::Int4(v), DataType::Numeric) => Ok(Value::Numeric(i128::from(v))),
            (Value::Int8(v), DataType::Numeric) => Ok(Value::Numeric(i128::from(v))),
            (Value::Text(s), DataType::Numeric) => s
                .trim()
                .parse::<i128>()
                .map(Value::Numeric)
                .map_err(|_| invalid_text(&s, DataType::Numeric)),
            (Value::Text(s), DataType::Jsonb) => crate::jsonb::canonico(&s).map(Value::Text),
            (Value::Text(s), DataType::Uuid) => match parse_uuid(&s) {
                Some(bytes) => Ok(Value::Uuid(bytes)),
                None => Err(Error::new(
                    sqlstate::INVALID_TEXT_REPRESENTATION,
                    format!("invalid input syntax for type uuid: \"{s}\""),
                )),
            },

            // Sessão em UTC: os microssegundos são os mesmos nos dois tipos.
            (Value::Timestamp(us) | Value::TimestampTz(us), DataType::Timestamp) => {
                Ok(Value::Timestamp(us))
            }
            (Value::Timestamp(us) | Value::TimestampTz(us), DataType::TimestampTz) => {
                Ok(Value::TimestampTz(us))
            }
            (Value::Text(s), DataType::Timestamp | DataType::TimestampTz) => {
                let com_fuso = ty == DataType::TimestampTz;
                let (local, deslocamento) =
                    crate::datetime::ler(&s).map_err(|erro| match erro {
                        crate::datetime::ErroData::Formato => Error::new(
                            sqlstate::INVALID_DATETIME_FORMAT,
                            format!("invalid input syntax for type {}: \"{}\"", ty.name(), s),
                        ),
                        crate::datetime::ErroData::Intervalo => Error::new(
                            sqlstate::DATETIME_FIELD_OVERFLOW,
                            format!("date/time field value out of range: \"{s}\""),
                        ),
                    })?;
                // Em `timestamp` o deslocamento é ignorado, como no Postgres.
                let utc = match (com_fuso, deslocamento) {
                    (true, Some(off)) => local - off * 1_000_000,
                    _ => local,
                };
                Ok(if com_fuso {
                    Value::TimestampTz(utc)
                } else {
                    Value::Timestamp(utc)
                })
            }

            (Value::Text(s), DataType::Int4) => parse_text(&s, DataType::Int4).and_then(|n| {
                i32::try_from(n)
                    .map(Value::Int4)
                    .map_err(|_| out_of_range())
            }),
            (Value::Text(s), DataType::Int8) => parse_text(&s, DataType::Int8).map(Value::Int8),
            (Value::Text(s), DataType::Float8) => s
                .trim()
                .parse::<f64>()
                .map(Value::Float8)
                .map_err(|_| invalid_text(&s, DataType::Float8)),
            (Value::Text(s), DataType::Bool) => parse_bool(&s)
                .map(Value::Bool)
                .ok_or_else(|| invalid_text(&s, DataType::Bool)),

            // Conversão de entrada/saída para texto: é uma atribuição implícita no Postgres.
            (v, DataType::Text) => Ok(Value::Text(io_text(&v))),

            (v, ty) => Err(mismatch(v.data_type(), ty)),
        }
    }

    /// Valor a partir do texto do protocolo, já no tipo pedido (`'1'` para `int4` vira `1`).
    pub fn from_text(ty: DataType, s: &str) -> Result<Value> {
        Value::Text(s.to_owned()).coerce_to(ty)
    }

    /// Texto como o Postgres exibe no protocolo: `None` para `NULL`, booleanos como `t`/`f`.
    pub fn to_text(&self) -> Option<String> {
        match self {
            Value::Null => None,
            Value::Int4(v) => Some(v.to_string()),
            Value::Int8(v) => Some(v.to_string()),
            Value::Float8(v) => Some(v.to_string()),
            Value::Text(s) => Some(s.clone()),
            Value::Bool(true) => Some("t".to_owned()),
            Value::Bool(false) => Some("f".to_owned()),
            Value::Timestamp(us) => Some(crate::datetime::formatar(*us, false)),
            Value::TimestampTz(us) => Some(crate::datetime::formatar(*us, true)),
            Value::Uuid(b) => Some(format_uuid(b)),
            Value::Numeric(n) => Some(n.to_string()),
        }
    }

    /// Comparação SQL. Retorna `None` (desconhecido) quando algum lado é `NULL`.
    pub fn sql_cmp(&self, other: &Value) -> Result<Option<Ordering>> {
        use Value::*;
        Ok(match (self, other) {
            (Null, _) | (_, Null) => None,
            (Int4(a), Int4(b)) => Some(a.cmp(b)),
            (Int4(_) | Int8(_), Int4(_) | Int8(_)) => Some(as_i64(self).cmp(&as_i64(other))),
            (Numeric(_) | Int4(_) | Int8(_), Numeric(_) | Int4(_) | Int8(_)) => {
                Some(as_i128(self).cmp(&as_i128(other)))
            }
            (
                Int4(_) | Int8(_) | Numeric(_) | Float8(_),
                Int4(_) | Int8(_) | Numeric(_) | Float8(_),
            ) => Some(as_f64(self).total_cmp(&as_f64(other))),
            (Text(a), Text(b)) => Some(a.cmp(b)),
            (Bool(a), Bool(b)) => Some(a.cmp(b)),
            (Timestamp(a) | TimestampTz(a), Timestamp(b) | TimestampTz(b)) => Some(a.cmp(b)),
            (Uuid(a), Uuid(b)) => Some(a.cmp(b)),
            (a, b) => {
                return Err(Error::new(
                    sqlstate::UNDEFINED_FUNCTION,
                    format!(
                        "operator does not exist: {} = {}",
                        type_label(a.data_type()),
                        type_label(b.data_type())
                    ),
                ));
            }
        })
    }
}

/// Texto de conversão de tipo para `text` (ex.: `true::text` vira `'true'`).
/// Diferente de `to_text`, que é o formato do protocolo (`t`/`f`).
fn io_text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Int4(n) => n.to_string(),
        Value::Int8(n) => n.to_string(),
        Value::Float8(n) => n.to_string(),
        Value::Text(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Timestamp(us) => crate::datetime::formatar(*us, false),
        Value::TimestampTz(us) => crate::datetime::formatar(*us, true),
        Value::Uuid(b) => format_uuid(b),
        Value::Numeric(n) => n.to_string(),
    }
}

/// Lê um `uuid` como o Postgres: 32 dígitos hexadecimais, com hífens só depois de cada grupo
/// de 4 dígitos, e opcionalmente entre chaves. Maiúsculas e minúsculas valem igual.
pub fn parse_uuid(texto: &str) -> Option<[u8; 16]> {
    let t = texto;
    let t = match t.strip_prefix('{') {
        Some(resto) => resto.strip_suffix('}')?,
        None => t,
    };
    let mut digitos = [0u8; 32];
    let mut n = 0usize;
    for c in t.chars() {
        if c == '-' {
            if n == 0 || !n.is_multiple_of(4) || n >= 32 {
                return None;
            }
            continue;
        }
        let v = c.to_digit(16)? as u8;
        if n >= 32 {
            return None;
        }
        digitos[n] = v;
        n += 1;
    }
    if n != 32 {
        return None;
    }
    let mut out = [0u8; 16];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = (digitos[2 * i] << 4) | digitos[2 * i + 1];
    }
    Some(out)
}

/// Escreve um `uuid` no formato do Postgres: minúsculas, com hífens em 8-4-4-4-12.
pub fn format_uuid(b: &[u8; 16]) -> String {
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

fn as_i64(v: &Value) -> i64 {
    match v {
        Value::Int4(n) => i64::from(*n),
        Value::Int8(n) => *n,
        _ => unreachable!("as_i64 chamado com tipo não inteiro"),
    }
}

fn as_i128(v: &Value) -> i128 {
    match v {
        Value::Int4(n) => i128::from(*n),
        Value::Int8(n) => i128::from(*n),
        Value::Numeric(n) => *n,
        _ => unreachable!("as_i128 chamado com tipo não inteiro"),
    }
}

fn as_f64(v: &Value) -> f64 {
    match v {
        Value::Int4(n) => f64::from(*n),
        Value::Int8(n) => *n as f64,
        Value::Numeric(n) => *n as f64,
        Value::Float8(n) => *n,
        _ => unreachable!("as_f64 chamado com tipo não numérico"),
    }
}

fn type_label(ty: Option<DataType>) -> &'static str {
    ty.map_or("unknown", DataType::name)
}

fn out_of_range() -> Error {
    Error::new(sqlstate::NUMERIC_VALUE_OUT_OF_RANGE, "integer out of range")
}

/// `smallint`: cabe em 16 bits, guardado como `Int4`.
fn small(n: i64) -> Result<Value> {
    i16::try_from(n)
        .map(|x| Value::Int4(i32::from(x)))
        .map_err(|_| {
            Error::new(
                sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
                "smallint out of range",
            )
        })
}

fn invalid_text(s: &str, ty: DataType) -> Error {
    Error::new(
        sqlstate::INVALID_TEXT_REPRESENTATION,
        format!("invalid input syntax for type {}: \"{}\"", ty.name(), s),
    )
}

fn mismatch(from: Option<DataType>, to: DataType) -> Error {
    Error::new(
        sqlstate::DATATYPE_MISMATCH,
        format!(
            "column is of type {} but expression is of type {}",
            to.name(),
            type_label(from)
        ),
    )
}

fn parse_text(s: &str, ty: DataType) -> Result<i64> {
    s.trim().parse::<i64>().map_err(|_| invalid_text(s, ty))
}

fn parse_bool(s: &str) -> Option<bool> {
    match s.trim().to_ascii_lowercase().as_str() {
        "t" | "true" | "y" | "yes" | "on" | "1" => Some(true),
        "f" | "false" | "n" | "no" | "off" | "0" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coerce_texto_para_inteiro() {
        assert_eq!(
            Value::Text(" 42 ".into())
                .coerce_to(DataType::Int4)
                .unwrap(),
            Value::Int4(42)
        );
    }

    #[test]
    fn coerce_texto_invalido_gera_22p02() {
        let err = Value::Text("abc".into())
            .coerce_to(DataType::Int4)
            .unwrap_err();
        assert_eq!(err.code(), "22P02");
    }

    #[test]
    fn overflow_int4_gera_22003() {
        let err = Value::Int8(i64::from(i32::MAX) + 1)
            .coerce_to(DataType::Int4)
            .unwrap_err();
        assert_eq!(err.code(), "22003");
    }

    #[test]
    fn bool_para_texto_usa_io_do_postgres() {
        assert_eq!(
            Value::Bool(true).coerce_to(DataType::Text).unwrap(),
            Value::Text("true".into())
        );
    }

    #[test]
    fn inteiro_para_texto_e_atribuicao_implicita() {
        assert_eq!(
            Value::Int4(7).coerce_to(DataType::Text).unwrap(),
            Value::Text("7".into())
        );
    }

    #[test]
    fn null_aceita_qualquer_tipo() {
        assert_eq!(Value::Null.coerce_to(DataType::Bool).unwrap(), Value::Null);
    }

    #[test]
    fn null_comparado_resulta_em_desconhecido() {
        assert_eq!(Value::Null.sql_cmp(&Value::Null).unwrap(), None);
        assert_eq!(Value::Int4(1).sql_cmp(&Value::Null).unwrap(), None);
    }

    #[test]
    fn inteiros_de_tamanhos_diferentes_comparam_numericamente() {
        assert_eq!(
            Value::Int4(2).sql_cmp(&Value::Int8(2)).unwrap(),
            Some(Ordering::Equal)
        );
    }

    #[test]
    fn comparacao_de_tipos_incompativeis_gera_42883() {
        let err = Value::Int4(1)
            .sql_cmp(&Value::Text("1".into()))
            .unwrap_err();
        assert_eq!(err.code(), "42883");
    }

    #[test]
    fn texto_de_booleano_segue_postgres() {
        assert_eq!(Value::Bool(true).to_text().as_deref(), Some("t"));
        assert_eq!(Value::Bool(false).to_text().as_deref(), Some("f"));
        assert_eq!(Value::Null.to_text(), None);
    }
}
