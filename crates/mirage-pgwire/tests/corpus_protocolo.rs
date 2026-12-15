//! Etapa 5: o corpus compartilhado roda pelo protocolo (Simple Query).
//! Um servidor novo por arquivo de caso, como no runner direto do mirage.

#[path = "../../mirage-sql/tests/common/mod.rs"]
mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use common::{Kind, parse};
use mirage_core::Database;
use postgres::{NoTls, SimpleQueryMessage};
use tokio::net::TcpListener;

/// Sobe um servidor novo num runtime próprio e devolve a porta.
fn start_server() -> u16 {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().expect("runtime");
        rt.block_on(async move {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
            tx.send(listener.local_addr().expect("addr").port())
                .expect("canal");
            let db = Arc::new(Mutex::new(Database::new()));
            mirage_pgwire::serve(listener, db).await.expect("serve");
        });
    });
    rx.recv().expect("porta")
}

fn connect(port: u16) -> postgres::Client {
    postgres::Client::connect(
        &format!("host=127.0.0.1 port={port} user=teste dbname=mirage"),
        NoTls,
    )
    .expect("conectar")
}

/// Linhas de um resultado, na renderização do corpus.
fn rows_of(msgs: &[SimpleQueryMessage]) -> Vec<String> {
    msgs.iter()
        .filter_map(|m| match m {
            SimpleQueryMessage::Row(row) => Some(
                (0..row.len())
                    .map(|i| match row.get(i) {
                        None => "NULL".to_owned(),
                        Some("") => "(empty)".to_owned(),
                        Some(s) => s.to_owned(),
                    })
                    .collect::<Vec<_>>()
                    .join("\t"),
            ),
            _ => None,
        })
        .collect()
}

fn run_case(path: &Path) -> Vec<String> {
    let name = path.file_name().unwrap().to_string_lossy().into_owned();
    let text = fs::read_to_string(path).expect("ler caso");
    let port = start_server();
    let mut client = connect(port);
    let mut failures = Vec::new();

    for rec in parse(&text) {
        let where_ = format!("{name}:{}", rec.line);
        match (&rec.kind, client.simple_query(&rec.sql)) {
            (Kind::StatementOk, Ok(_)) => {}
            (Kind::StatementOk, Err(e)) => {
                failures.push(format!("{where_}: esperava ok, veio {:?} ({e})", code(&e)));
            }
            (Kind::StatementError(expected), Err(e)) => {
                if code(&e).as_deref() != Some(expected.as_str()) {
                    failures.push(format!(
                        "{where_}: esperava {expected}, veio {:?} ({e})",
                        code(&e)
                    ));
                }
            }
            (Kind::StatementError(expected), Ok(_)) => {
                failures.push(format!("{where_}: esperava erro {expected}, mas executou"));
            }
            (Kind::Query, Err(e)) => {
                failures.push(format!("{where_}: erro inesperado {:?} ({e})", code(&e)));
            }
            (Kind::Query, Ok(msgs)) => {
                let actual = rows_of(&msgs);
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

fn code(e: &postgres::Error) -> Option<String> {
    e.code().map(|c| c.code().to_owned())
}

fn case_files() -> Vec<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../corpus/cases");
    let mut files: Vec<PathBuf> = fs::read_dir(&dir)
        .expect("abrir corpus")
        .map(|entry| entry.unwrap().path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "slt"))
        .collect();
    files.sort();
    files
}

#[test]
fn corpus_via_protocolo() {
    let failures: Vec<String> = case_files().iter().flat_map(|f| run_case(f)).collect();
    assert!(
        failures.is_empty(),
        "{} divergência(s) pelo protocolo:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
fn erro_tem_sqlstate() {
    let port = start_server();
    let mut client = connect(port);
    let err = client.simple_query("SELECT * FROM nao_existe").unwrap_err();
    assert_eq!(err.code().unwrap().code(), "42P01");
}

#[test]
fn varios_comandos_em_uma_consulta() {
    let port = start_server();
    let mut client = connect(port);
    let msgs = client.simple_query("select 1; select 'a'").unwrap();
    assert_eq!(rows_of(&msgs), vec!["1".to_owned(), "a".to_owned()]);
}
