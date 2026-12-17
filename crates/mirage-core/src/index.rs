//! Índice da chave primária: mapa de chave para a posição da linha em `Table::rows`.
//!
//! O índice não guarda linhas, só posições. Quem muda as linhas é `Table`, e ele mantém o
//! índice junto. Ver `docs/PLANO-PK-E-DML.md`, decisões D1 a D4.

use std::collections::HashMap;

use crate::types::{DataType, Value};

/// Chave já normalizada para comparação por igualdade.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum IndexKey {
    Int(i64),
    Text(String),
    Bool(bool),
    Uuid([u8; 16]),
    /// Bits de um `f64` normalizados: `-0.0` vira `0.0` e o NaN é canônico.
    Float(u64),
    /// `numeric` inteiro. Não cabe em `Int` quando passa de `i64`.
    Numeric(i128),
}

/// Resultado de preparar uma consulta por chave.
#[derive(Debug, Clone, PartialEq)]
pub enum Probe {
    /// Buscar esta chave no índice.
    Key(IndexKey),
    /// Nenhuma linha pode casar (o valor é NULL, e `NULL = x` nunca é verdadeiro).
    Nenhuma,
    /// O índice não serve para esta comparação: usar a varredura.
    Varrer,
}

impl IndexKey {
    /// Chave gravada a partir de um valor já coercido para o tipo da coluna.
    /// `None` só para NULL, que uma chave primária nunca guarda.
    pub fn stored(v: &Value) -> Option<IndexKey> {
        match v {
            Value::Null => None,
            Value::Int4(n) => Some(IndexKey::Int(i64::from(*n))),
            Value::Int8(n) => Some(IndexKey::Int(*n)),
            Value::Text(s) => Some(IndexKey::Text(s.clone())),
            Value::Bool(b) => Some(IndexKey::Bool(*b)),
            Value::Uuid(b) => Some(IndexKey::Uuid(*b)),
            Value::Numeric(n) => Some(IndexKey::Numeric(*n)),
            // Datas são guardadas como o inteiro de microssegundos.
            Value::Timestamp(us) | Value::TimestampTz(us) => Some(IndexKey::Int(*us)),
            Value::Float8(f) => {
                let canonico = if *f == 0.0 {
                    0.0
                } else if f.is_nan() {
                    f64::NAN
                } else {
                    *f
                };
                Some(IndexKey::Float(canonico.to_bits()))
            }
        }
    }

    /// Chave para uma consulta `coluna = valor`. Não converte o valor: `9999999999` contra uma
    /// coluna `int4` dá uma chave que não existe, e a consulta devolve vazio, sem erro.
    ///
    /// Colunas `float8` sempre usam a varredura, porque a comparação de ponto flutuante em
    /// `sql_cmp` separa `-0.0` de `0.0`, e o índice não pode responder de outro jeito.
    pub fn probe(v: &Value, col_ty: DataType) -> Probe {
        if v.is_null() {
            return Probe::Nenhuma;
        }
        match (v, col_ty) {
            (Value::Int4(n), DataType::Int2 | DataType::Int4 | DataType::Int8) => {
                Probe::Key(IndexKey::Int(i64::from(*n)))
            }
            (Value::Int8(n), DataType::Int2 | DataType::Int4 | DataType::Int8) => {
                Probe::Key(IndexKey::Int(*n))
            }
            (Value::Text(s), DataType::Text) => Probe::Key(IndexKey::Text(s.clone())),
            (Value::Bool(b), DataType::Bool) => Probe::Key(IndexKey::Bool(*b)),
            (Value::Uuid(b), DataType::Uuid) => Probe::Key(IndexKey::Uuid(*b)),
            // `jsonb` guarda o texto canônico, então a igualdade de texto é a igualdade do valor.
            (Value::Text(s), DataType::Jsonb) => Probe::Key(IndexKey::Text(s.clone())),
            (
                Value::Timestamp(us) | Value::TimestampTz(us),
                DataType::Timestamp | DataType::TimestampTz,
            ) => Probe::Key(IndexKey::Int(*us)),
            _ => Probe::Varrer,
        }
    }
}

/// Índice da chave primária de uma tabela.
#[derive(Debug, Clone)]
pub struct PkIndex {
    /// Posição da coluna da chave em cada linha.
    pub col: usize,
    map: HashMap<IndexKey, usize>,
}

impl PkIndex {
    pub fn new(col: usize) -> Self {
        Self {
            col,
            map: HashMap::new(),
        }
    }

    /// Posição da linha com esta chave, se existir.
    pub fn get(&self, key: &IndexKey) -> Option<usize> {
        self.map.get(key).copied()
    }

    pub(crate) fn insert(&mut self, key: IndexKey, pos: usize) {
        self.map.insert(key, pos);
    }

    pub(crate) fn remove(&mut self, key: &IndexKey) {
        self.map.remove(key);
    }

    /// Desconta, de cada posição restante, quantas linhas removidas vinham antes dela.
    /// As entradas das linhas removidas precisam ter saído antes (ver `remove`).
    /// `removed` está ordenado e sem repetição.
    pub(crate) fn shift_after_delete(&mut self, removed: &[usize]) {
        for pos in self.map.values_mut() {
            *pos -= removed.partition_point(|&r| r < *pos);
        }
    }

    #[cfg(test)]
    pub(crate) fn entries(&self) -> HashMap<IndexKey, usize> {
        self.map.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn int4_e_int8_com_o_mesmo_valor_viram_a_mesma_chave() {
        assert_eq!(
            IndexKey::stored(&Value::Int4(1)),
            IndexKey::stored(&Value::Int8(1))
        );
    }

    #[test]
    fn zero_e_menos_zero_viram_a_mesma_chave() {
        assert_eq!(
            IndexKey::stored(&Value::Float8(0.0)),
            IndexKey::stored(&Value::Float8(-0.0))
        );
    }

    #[test]
    fn nan_e_canonico() {
        let a = IndexKey::stored(&Value::Float8(f64::NAN));
        let b = IndexKey::stored(&Value::Float8(-f64::NAN));
        assert_eq!(a, b);
    }

    #[test]
    fn null_nao_tem_chave() {
        assert_eq!(IndexKey::stored(&Value::Null), None);
    }

    #[test]
    fn probe_inteiro_fora_do_intervalo_da_coluna_nao_da_erro() {
        assert_eq!(
            IndexKey::probe(&Value::Int8(9_999_999_999), DataType::Int4),
            Probe::Key(IndexKey::Int(9_999_999_999))
        );
    }

    #[test]
    fn probe_de_float_contra_coluna_inteira_varre() {
        assert_eq!(
            IndexKey::probe(&Value::Float8(1.5), DataType::Int4),
            Probe::Varrer
        );
    }

    #[test]
    fn probe_de_null_nao_casa_com_nada() {
        assert_eq!(
            IndexKey::probe(&Value::Null, DataType::Int4),
            Probe::Nenhuma
        );
    }

    #[test]
    fn coluna_float_sempre_varre() {
        assert_eq!(
            IndexKey::probe(&Value::Float8(1.0), DataType::Float8),
            Probe::Varrer
        );
        assert_eq!(
            IndexKey::probe(&Value::Int4(1), DataType::Float8),
            Probe::Varrer
        );
    }
}
