//! Plano lógico: a forma normalizada dos comandos que o executor entende.
//! Não contém nada de SQL textual; quem traduz é o `mirage-sql`.

use crate::catalog::{Column, TableName};
use crate::types::{DataType, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CmpOp {
    Eq,
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    /// Referência a coluna, já normalizada (identificadores sem aspas em minúsculas).
    Column(String),
    Literal(Value),
    /// Parâmetro `$n` (1-based). Sem valor vinculado, a avaliação gera `42P02`.
    Param(usize),
    Not(Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
    Compare {
        op: CmpOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    IsNull {
        expr: Box<Expr>,
        negated: bool,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum SelectItem {
    Wildcard,
    Expr { expr: Expr, alias: Option<String> },
}

#[derive(Debug, Clone, PartialEq)]
pub struct OrderBy {
    pub expr: Expr,
    pub desc: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Select {
    pub from: Option<TableName>,
    pub projection: Vec<SelectItem>,
    pub filter: Option<Expr>,
    pub order_by: Vec<OrderBy>,
    /// Expressões constantes, avaliadas antes de ler as linhas.
    pub limit: Option<Expr>,
    pub offset: Option<Expr>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Statement {
    CreateSchema {
        name: String,
        if_not_exists: bool,
    },
    DropSchema {
        name: String,
        if_exists: bool,
        cascade: bool,
    },
    SetSearchPath(Vec<String>),
    CreateTable {
        name: TableName,
        columns: Vec<Column>,
        if_not_exists: bool,
    },
    Insert {
        table: TableName,
        /// Lista de colunas explícita; `None` significa todas, na ordem da tabela.
        columns: Option<Vec<String>>,
        /// Expressões por linha; são avaliadas antes de qualquer escrita.
        rows: Vec<Vec<Expr>>,
    },
    Select(Select),
}

/// Metadado de uma coluna do resultado.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnMeta {
    pub name: String,
    pub ty: DataType,
}

/// Resultado de um comando. Comandos sem linhas devolvem `rows` vazio.
#[derive(Debug, Clone, PartialEq)]
pub struct QueryResult {
    pub columns: Vec<ColumnMeta>,
    pub rows: Vec<Vec<Value>>,
    /// Tag de comando no formato do Postgres, por exemplo `INSERT 0 2` ou `SELECT 1`.
    pub command_tag: String,
}
