//! Executa o corpus compartilhado em `corpus/cases` contra o mirage.

mod common;

use std::fs;
use std::path::{Path, PathBuf};

use common::{Kind, cell, parse};
use mirage_core::{Database, Session};
use mirage_sql::execute;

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
