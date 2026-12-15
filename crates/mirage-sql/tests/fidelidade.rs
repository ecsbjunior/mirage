//! Fidelidade contra o PostgreSQL real: roda o mesmo corpus no Postgres e confere
//! que ele produz exatamente o que o corpus espera.
//!
//! Só roda com `MIRAGE_PG_URL` definida, por exemplo:
//!   MIRAGE_PG_URL=postgres://postgres:postgres@localhost:55432/mirage_fidelity
//!
//! Cada caso roda dentro de uma transação que é desfeita no fim, então o banco
//! apontado não fica com lixo. Use um banco dedicado a testes.

mod common;

use std::fs;
use std::path::{Path, PathBuf};

use common::{Kind, parse};
use postgres::{Client, NoTls, SimpleQueryMessage};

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

/// Renderização igual à do runner do mirage: NULL, (empty) e texto cru do protocolo.
fn render_row(row: &postgres::SimpleQueryRow) -> String {
    (0..row.len())
        .map(|i| match row.get(i) {
            None => "NULL".to_owned(),
            Some("") => "(empty)".to_owned(),
            Some(s) => s.to_owned(),
        })
        .collect::<Vec<_>>()
        .join("\t")
}

fn run_case(client: &mut Client, path: &Path) -> Vec<String> {
    let name = path.file_name().unwrap().to_string_lossy().into_owned();
    let text = fs::read_to_string(path).expect("ler caso");
    if text.lines().any(|l| l.trim() == "# transacao-propria") {
        return run_own_transaction(client, &text, &name);
    }
    let mut failures = Vec::new();

    client.batch_execute("BEGIN").expect("abrir transação");
    for (n, rec) in parse(&text).iter().enumerate() {
        if rec.skip_postgres {
            continue;
        }
        let where_ = format!("{name}:{}", rec.line);
        let sp = format!("rec_{n}");
        client.batch_execute(&format!("SAVEPOINT {sp}")).unwrap();
        let outcome = client.simple_query(&rec.sql);
        match (&rec.kind, outcome) {
            (Kind::StatementOk, Ok(_)) => {
                client
                    .batch_execute(&format!("RELEASE SAVEPOINT {sp}"))
                    .unwrap();
            }
            (Kind::StatementOk, Err(e)) => {
                failures.push(format!(
                    "{where_}: Postgres esperava ok, veio {:?} ({})",
                    code(&e),
                    e
                ));
                client
                    .batch_execute(&format!("ROLLBACK TO SAVEPOINT {sp}"))
                    .unwrap();
            }
            (Kind::StatementError(expected), Err(e)) => {
                if code(&e).as_deref() != Some(expected.as_str()) {
                    failures.push(format!(
                        "{where_}: corpus espera {expected}, Postgres deu {:?} ({})",
                        code(&e),
                        e
                    ));
                }
                client
                    .batch_execute(&format!("ROLLBACK TO SAVEPOINT {sp}"))
                    .unwrap();
            }
            (Kind::StatementError(expected), Ok(_)) => {
                failures.push(format!(
                    "{where_}: corpus espera erro {expected}, Postgres executou"
                ));
                client
                    .batch_execute(&format!("RELEASE SAVEPOINT {sp}"))
                    .unwrap();
            }
            (Kind::Query, Err(e)) => {
                failures.push(format!("{where_}: Postgres erro {:?} ({})", code(&e), e));
                client
                    .batch_execute(&format!("ROLLBACK TO SAVEPOINT {sp}"))
                    .unwrap();
            }
            (Kind::Query, Ok(msgs)) => {
                client
                    .batch_execute(&format!("RELEASE SAVEPOINT {sp}"))
                    .unwrap();
                let actual: Vec<String> = msgs
                    .iter()
                    .filter_map(|m| match m {
                        SimpleQueryMessage::Row(row) => Some(render_row(row)),
                        _ => None,
                    })
                    .collect();
                if actual != rec.expected {
                    failures.push(format!(
                        "{where_}: Postgres diferente do corpus\n    corpus:   {:?}\n    postgres: {:?}",
                        rec.expected, actual
                    ));
                }
            }
        }
    }
    client
        .batch_execute("ROLLBACK")
        .expect("desfazer transação");
    failures
}

/// Arquivo que controla a própria transação (BEGIN, COMMIT, ROLLBACK). Roda sem o BEGIN e os
/// savepoints do harness, porque eles seriam fechados pelo próprio arquivo. A diretiva
/// `# limpar: t1, t2` lista as tabelas que o arquivo cria, para que cada execução comece limpa.
fn run_own_transaction(client: &mut Client, text: &str, name: &str) -> Vec<String> {
    let mut failures = Vec::new();
    if let Some(lista) = text
        .lines()
        .find_map(|l| l.trim().strip_prefix("# limpar:"))
    {
        client
            .batch_execute(&format!("DROP TABLE IF EXISTS {}", lista.trim()))
            .expect("limpar tabelas do caso");
    }
    for rec in parse(text) {
        if rec.skip_postgres {
            continue;
        }
        let where_ = format!("{name}:{}", rec.line);
        let outcome = client.simple_query(&rec.sql);
        match (&rec.kind, outcome) {
            (Kind::StatementOk, Ok(_)) => {}
            (Kind::StatementOk, Err(e)) => {
                failures.push(format!(
                    "{where_}: Postgres esperava ok, veio {:?} ({})",
                    code(&e),
                    e
                ));
            }
            (Kind::StatementError(expected), Err(e)) => {
                if code(&e).as_deref() != Some(expected.as_str()) {
                    failures.push(format!(
                        "{where_}: corpus espera {expected}, Postgres deu {:?} ({})",
                        code(&e),
                        e
                    ));
                }
            }
            (Kind::StatementError(expected), Ok(_)) => {
                failures.push(format!(
                    "{where_}: corpus espera erro {expected}, Postgres executou"
                ));
            }
            (Kind::Query, Err(e)) => {
                failures.push(format!("{where_}: Postgres erro {:?} ({})", code(&e), e));
            }
            (Kind::Query, Ok(msgs)) => {
                let actual: Vec<String> = msgs
                    .iter()
                    .filter_map(|m| match m {
                        SimpleQueryMessage::Row(row) => Some(render_row(row)),
                        _ => None,
                    })
                    .collect();
                if actual != rec.expected {
                    failures.push(format!(
                        "{where_}: Postgres diferente do corpus\n    corpus:   {:?}\n    postgres: {:?}",
                        rec.expected, actual
                    ));
                }
            }
        }
    }
    // Pode não haver transação aberta: nesse caso o Postgres só avisa.
    let _ = client.batch_execute("ROLLBACK");
    failures
}

fn code(e: &postgres::Error) -> Option<String> {
    e.code().map(|c| c.code().to_owned())
}

#[test]
fn corpus_bate_com_postgres_real() {
    let Ok(url) = std::env::var("MIRAGE_PG_URL") else {
        eprintln!("MIRAGE_PG_URL não definida: teste de fidelidade pulado");
        return;
    };
    let mut client = Client::connect(&url, NoTls).expect("conectar ao Postgres");
    let failures: Vec<String> = case_files()
        .iter()
        .flat_map(|f| run_case(&mut client, f))
        .collect();
    assert!(
        failures.is_empty(),
        "{} divergência(s) com o Postgres:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
