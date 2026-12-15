use mirage_core::{Database, Session, Value};
use mirage_sql::execute;

fn last_rows(db: &mut Database, s: &mut Session, sql: &str) -> Vec<Vec<Value>> {
    execute(db, s, sql).unwrap().pop().unwrap().rows
}

fn err_code(db: &mut Database, s: &mut Session, sql: &str) -> &'static str {
    execute(db, s, sql).unwrap_err().code()
}

#[test]
fn fluxo_completo_do_criterio_de_testavel() {
    let mut db = Database::new();
    let mut s = Session::new();
    execute(
        &mut db,
        &mut s,
        "CREATE SCHEMA teste_1; CREATE SCHEMA teste_2;",
    )
    .unwrap();
    execute(&mut db, &mut s, "SET search_path TO teste_1;").unwrap();
    execute(
        &mut db,
        &mut s,
        "CREATE TABLE usuarios (id int4 NOT NULL, nome text, ativo bool);",
    )
    .unwrap();
    let r = execute(
        &mut db,
        &mut s,
        "INSERT INTO usuarios VALUES (1, 'Ana', true), (2, NULL, false);",
    )
    .unwrap();
    assert_eq!(r[0].command_tag, "INSERT 0 2");

    let rows = last_rows(
        &mut db,
        &mut s,
        "SELECT id, nome FROM usuarios WHERE ativo = true;",
    );
    assert_eq!(rows, vec![vec![Value::Int4(1), Value::Text("Ana".into())]]);

    let rows = last_rows(&mut db, &mut s, "SELECT * FROM teste_1.usuarios;");
    assert_eq!(rows.len(), 2);

    execute(&mut db, &mut s, "SET search_path TO teste_2;").unwrap();
    assert_eq!(
        err_code(&mut db, &mut s, "SELECT * FROM usuarios;"),
        "42P01"
    );

    execute(&mut db, &mut s, "DROP SCHEMA teste_1 CASCADE;").unwrap();
    assert!(db.schema("teste_1").is_none());
}

#[test]
fn identificadores_sem_aspas_sao_minusculos_e_com_aspas_preservam() {
    let mut db = Database::new();
    let mut s = Session::new();
    execute(&mut db, &mut s, "CREATE TABLE Pessoas (Id int4);").unwrap();
    execute(&mut db, &mut s, "INSERT INTO PESSOAS VALUES (5);").unwrap();
    assert_eq!(
        last_rows(&mut db, &mut s, "select ID from pessoas"),
        vec![vec![Value::Int4(5)]]
    );
    assert_eq!(
        err_code(&mut db, &mut s, r#"SELECT * FROM "Pessoas""#),
        "42P01"
    );
}

#[test]
fn sintaxe_invalida_gera_42601() {
    let mut db = Database::new();
    let mut s = Session::new();
    assert_eq!(err_code(&mut db, &mut s, "SELEC 1"), "42601");
}

#[test]
fn comando_nao_suportado_gera_0a000() {
    let mut db = Database::new();
    let mut s = Session::new();
    assert_eq!(
        err_code(&mut db, &mut s, "UPDATE usuarios SET id = 1 RETURNING id"),
        "0A000"
    );
    assert_eq!(
        err_code(&mut db, &mut s, "SELECT 1 UNION SELECT 2"),
        "0A000"
    );
}

#[test]
fn select_sem_from_e_alias() {
    let mut db = Database::new();
    let mut s = Session::new();
    let r = execute(&mut db, &mut s, "SELECT 1 AS um;").unwrap();
    assert_eq!(r[0].columns[0].name, "um");
    assert_eq!(r[0].rows, vec![vec![Value::Int4(1)]]);
}

#[test]
fn order_limit_offset_via_sql() {
    let mut db = Database::new();
    let mut s = Session::new();
    execute(&mut db, &mut s, "CREATE TABLE n (v int4);").unwrap();
    execute(&mut db, &mut s, "INSERT INTO n VALUES (3), (1), (2);").unwrap();
    let rows = last_rows(
        &mut db,
        &mut s,
        "SELECT v FROM n ORDER BY v DESC LIMIT 2 OFFSET 0;",
    );
    assert_eq!(rows, vec![vec![Value::Int4(3)], vec![Value::Int4(2)]]);
}
