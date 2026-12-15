//! Parser do corpus compartilhado (`corpus/cases`), usado pelos testes de corpus e de fidelidade.
//!
//! Registros, separados por linha em branco:
//! - `statement ok` seguido de SQL: deve executar sem erro.
//! - `statement error <SQLSTATE>` seguido de SQL: deve falhar com esse código.
//! - `query <tipos>` seguido de SQL, `----` e linhas esperadas separadas por tab.
//!   `NULL` é o valor nulo. Uma linha vazia após `----` significa zero linhas.
//! - Linhas que começam com `#` são comentários. `# skip: postgres` antes de um
//!   registro indica divergência conhecida: esse registro não roda no Postgres real.
#![allow(dead_code)]

use mirage_core::Value;

#[derive(Debug)]
pub enum Kind {
    StatementOk,
    StatementError(String),
    Query,
}

#[derive(Debug)]
pub struct Record {
    pub line: usize,
    pub kind: Kind,
    pub sql: String,
    pub expected: Vec<String>,
    /// `# skip: postgres` logo antes do registro: não roda no Postgres real.
    pub skip_postgres: bool,
}

pub fn parse(text: &str) -> Vec<Record> {
    let lines: Vec<&str> = text.lines().collect();
    let mut records = Vec::new();
    let mut skip_next = false;
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i].trim_end();
        if line.is_empty() || line.starts_with('#') {
            if line == "# skip: postgres" {
                skip_next = true;
            }
            i += 1;
            continue;
        }
        let start = i + 1;
        let kind = if line == "statement ok" {
            Kind::StatementOk
        } else if let Some(code) = line.strip_prefix("statement error ") {
            Kind::StatementError(code.trim().to_owned())
        } else if line.starts_with("query") {
            Kind::Query
        } else {
            panic!("linha {}: registro desconhecido: {line}", i + 1);
        };
        i += 1;

        let mut sql = Vec::new();
        while i < lines.len() && !lines[i].trim().is_empty() && lines[i].trim() != "----" {
            sql.push(lines[i]);
            i += 1;
        }

        let mut expected = Vec::new();
        if i < lines.len() && lines[i].trim() == "----" {
            i += 1;
            while i < lines.len() && !lines[i].trim().is_empty() {
                expected.push(lines[i].to_owned());
                i += 1;
            }
        }

        records.push(Record {
            line: start,
            kind,
            sql: sql.join("\n"),
            expected,
            skip_postgres: std::mem::take(&mut skip_next),
        });
    }
    records
}

/// Texto de uma célula como aparece no corpus.
pub fn cell(v: &Value) -> String {
    match v.to_text() {
        None => "NULL".to_owned(),
        Some(s) if s.is_empty() => "(empty)".to_owned(),
        Some(s) => s,
    }
}
