//! Executa o corpus compartilhado em `corpus/cases` (formato sqllogictest simplificado).
//!
//! Registros, separados por linha em branco:
//! - `statement ok` seguido de SQL: deve executar sem erro.
//! - `statement error <SQLSTATE>` seguido de SQL: deve falhar com esse código.
//! - `query <tipos>` seguido de SQL, `----` e linhas esperadas separadas por tab.
//!   `NULL` é o valor nulo. Uma linha vazia após `----` significa zero linhas.
//! - Linhas que começam com `#` são comentários.

use std::fs;
use std::path::{Path, PathBuf};

use mirage_core::{Database, Session, Value};
use mirage_sql::execute;

#[derive(Debug)]
enum Kind {
    StatementOk,
    StatementError(String),
    Query,
}

#[derive(Debug)]
struct Record {
    line: usize,
    kind: Kind,
    sql: String,
    expected: Vec<String>,
}

fn parse(text: &str) -> Vec<Record> {
    let lines: Vec<&str> = text.lines().collect();
    let mut records = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i].trim_end();
        if line.is_empty() || line.starts_with('#') {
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
        });
    }
    records
}

/// Texto de uma célula como aparece no corpus.
fn cell(v: &Value) -> String {
    match v.to_text() {
        None => "NULL".to_owned(),
        Some(s) if s.is_empty() => "(empty)".to_owned(),
        Some(s) => s,
    }
}

fn run_case(path: &Path) -> Vec<String> {
    let text = fs::read_to_string(path).expect("ler caso");
    let name = path.file_name().unwrap().to_string_lossy().into_owned();
    let mut db = Database::new();
    let mut session = Session::new();
    let mut failures = Vec::new();

    for rec in parse(&text) {
        let where_ = format!("{name}:{}", rec.line);
        match (&rec.kind, execute(&mut db, &mut session, &rec.sql)) {
            (Kind::StatementOk, Ok(_)) => {}
            (Kind::StatementOk, Err(e)) => {
                failures.push(format!(
                    "{where_}: esperava ok, veio {} ({})",
                    e.code(),
                    e.message()
                ));
            }
            (Kind::StatementError(code), Err(e)) => {
                if e.code() != code {
                    failures.push(format!(
                        "{where_}: esperava {code}, veio {} ({})",
                        e.code(),
                        e.message()
                    ));
                }
            }
            (Kind::StatementError(code), Ok(_)) => {
                failures.push(format!("{where_}: esperava erro {code}, mas executou"));
            }
            (Kind::Query, Err(e)) => {
                failures.push(format!(
                    "{where_}: erro inesperado {} ({})",
                    e.code(),
                    e.message()
                ));
            }
            (Kind::Query, Ok(results)) => {
                let last = results.last().expect("query sem resultado");
                let actual: Vec<String> = last
                    .rows
                    .iter()
                    .map(|row| row.iter().map(cell).collect::<Vec<_>>().join("\t"))
                    .collect();
                if actual != rec.expected {
                    failures.push(format!(
                        "{where_}: resultado diferente\n    esperado: {:?}\n    obtido:   {:?}",
                        rec.expected, actual
                    ));
                }
            }
        }
    }
    failures
}

fn case_files() -> Vec<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../corpus/cases");
    let mut files: Vec<PathBuf> = fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("abrir {}: {e}", dir.display()))
        .map(|entry| entry.unwrap().path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "slt"))
        .collect();
    files.sort();
    files
}

#[test]
fn corpus_compartilhado() {
    let files = case_files();
    assert!(!files.is_empty(), "nenhum caso encontrado");
    let failures: Vec<String> = files.iter().flat_map(|f| run_case(f)).collect();
    assert!(
        failures.is_empty(),
        "{} divergência(s):\n{}",
        failures.len(),
        failures.join("\n")
    );
}
