//! Vários schemas usados em paralelo sobre o mesmo banco (protegido por `Mutex`).
//! Cada thread só escreve e lê no próprio schema, usando nomes qualificados.

use std::sync::{Arc, Mutex};
use std::thread;

use mirage_core::{Database, Value};
use mirage_sql::execute;

const THREADS: i32 = 8;
const LINHAS: i32 = 200;

#[test]
fn schemas_em_paralelo_nao_se_misturam() {
    let db = Arc::new(Mutex::new(Database::new()));

    let handles: Vec<_> = (0..THREADS)
        .map(|t| {
            let db = Arc::clone(&db);
            thread::spawn(move || {
                let schema = format!("iso_{t}");
                let guard = |sql: &str| {
                    let mut d = db.lock().unwrap();
                    execute(&mut d, sql).unwrap_or_else(|e| panic!("{sql}: {e}"))
                };
                guard(&format!("CREATE SCHEMA {schema};"));
                guard(&format!("CREATE TABLE {schema}.itens (valor int4);"));
                for v in 0..LINHAS {
                    // Valor marcado com a thread para detectar qualquer mistura.
                    guard(&format!(
                        "INSERT INTO {schema}.itens VALUES ({});",
                        t * 1000 + v
                    ));
                }
                let r = guard(&format!("SELECT valor FROM {schema}.itens ORDER BY valor;"));
                let rows = r.last().unwrap().rows.clone();
                (t, rows)
            })
        })
        .collect();

    for h in handles {
        let (t, rows) = h.join().expect("thread não deve falhar");
        let esperado: Vec<Vec<Value>> = (0..LINHAS)
            .map(|v| vec![Value::Int4(t * 1000 + v)])
            .collect();
        assert_eq!(
            rows, esperado,
            "schema iso_{t} deve ter só as próprias linhas"
        );
    }

    let mut d = db.lock().unwrap();
    for t in 0..THREADS {
        execute(&mut d, &format!("DROP SCHEMA iso_{t} CASCADE;")).unwrap();
    }
}
