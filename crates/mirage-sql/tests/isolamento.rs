//! Vários schemas usados em paralelo sobre o mesmo banco (protegido por `Mutex`).
//! Cada thread só escreve e lê no próprio schema, usando nomes qualificados.

use std::sync::{Arc, Mutex};
use std::thread;

use mirage_core::{Database, Session, Value};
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
                let mut session = Session::new();
                let mut guard = |sql: &str| {
                    let mut d = db.lock().unwrap();
                    execute(&mut d, &mut session, sql).unwrap_or_else(|e| panic!("{sql}: {e}"))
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
    let mut session = Session::new();
    for t in 0..THREADS {
        execute(
            &mut d,
            &mut session,
            &format!("DROP SCHEMA iso_{t} CASCADE;"),
        )
        .unwrap();
    }
}

#[test]
fn sessoes_diferentes_tem_search_path_proprio() {
    let mut db = Database::new();
    let mut a = Session::new();
    let mut b = Session::new();
    execute(&mut db, &mut a, "CREATE SCHEMA sa; CREATE SCHEMA sb;").unwrap();
    execute(
        &mut db,
        &mut a,
        "CREATE TABLE sa.t (x int4); CREATE TABLE sb.t (x int4);",
    )
    .unwrap();
    execute(&mut db, &mut a, "INSERT INTO sa.t VALUES (1);").unwrap();
    execute(&mut db, &mut b, "INSERT INTO sb.t VALUES (2);").unwrap();

    execute(&mut db, &mut a, "SET search_path TO sa;").unwrap();
    execute(&mut db, &mut b, "SET search_path TO sb;").unwrap();

    let ra = execute(&mut db, &mut a, "SELECT x FROM t;").unwrap();
    let rb = execute(&mut db, &mut b, "SELECT x FROM t;").unwrap();
    assert_eq!(ra.last().unwrap().rows, vec![vec![Value::Int4(1)]]);
    assert_eq!(rb.last().unwrap().rows, vec![vec![Value::Int4(2)]]);
}
