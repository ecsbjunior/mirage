//! Derivada no `describe` (protocolo estendido) antes do bind: o comando ainda tem `$n` sem valor.

use mirage_core::exec::describe;
use mirage_core::prepare::prepare;
use mirage_core::{Database, Session};
use mirage_sql::{execute, parse};

fn banco() -> (Database, Session) {
    let mut db = Database::new();
    let mut s = Session::new();
    execute(
        &mut db,
        &mut s,
        "CREATE TABLE t (id int4 PRIMARY KEY, nome text)",
    )
    .unwrap();
    execute(
        &mut db,
        &mut s,
        "INSERT INTO t VALUES (1, 'a'), (2, 'b'), (3, 'c')",
    )
    .unwrap();
    (db, s)
}

#[test]
fn describe_de_derivada_com_parametro_sem_valor() {
    let (db, s) = banco();
    let stmt = parse("SELECT s.id FROM (SELECT id, nome FROM t WHERE id > $1) s WHERE s.id < $2")
        .unwrap()
        .pop()
        .unwrap();
    let prepared = prepare(&db, &s, stmt, &[]).unwrap();
    let cols = describe(&db, &s, &prepared.stmt).expect("describe com parâmetro sem valor");
    let nomes: Vec<&str> = cols.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(nomes, vec!["id"]);
}

#[test]
fn describe_de_union_com_parametro_sem_valor() {
    let (db, s) = banco();
    let stmt = parse("SELECT x.v FROM ((SELECT id AS v FROM t) UNION ALL (SELECT $1)) x")
        .unwrap()
        .pop()
        .unwrap();
    let prepared = prepare(&db, &s, stmt, &[]).unwrap();
    let cols = describe(&db, &s, &prepared.stmt).expect("describe de UNION com parâmetro");
    assert_eq!(cols.len(), 1);
}
