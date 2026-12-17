//! Etapa 6: UPDATE e DELETE viram plano, e o que não é suportado dá 0A000 (ou 42601 quando é erro de SQL).

use mirage_core::Database;
use mirage_core::Session;
use mirage_core::{CmpOp, Expr, Statement, TableName, Value};
use mirage_sql::{execute, parse};

fn plano(sql: &str) -> Statement {
    let mut v = parse(sql).unwrap();
    assert_eq!(v.len(), 1);
    v.pop().unwrap()
}

fn erro(sql: &str) -> &'static str {
    let mut db = Database::new();
    let mut s = Session::new();
    match parse(sql) {
        Err(e) => e.code(),
        Ok(_) => {
            // O parse aceitou: a recusa precisa vir da execução.
            execute(&mut db, &mut s, sql).unwrap_err().code()
        }
    }
}

#[test]
fn update_com_default_e_where_de_parametro() {
    let p = plano("UPDATE t SET a = 1, b = DEFAULT WHERE id = $1");
    assert_eq!(
        p,
        Statement::Update {
            table: TableName::unqualified("t"),
            assignments: vec![
                ("a".into(), Expr::Literal(Value::Int4(1))),
                ("b".into(), Expr::Default),
            ],
            filter: Some(Expr::Compare {
                op: CmpOp::Eq,
                left: Box::new(Expr::Column("id".into())),
                right: Box::new(Expr::Param(1)),
            }),
            from: None,
        }
    );
}

#[test]
fn delete_com_schema_e_is_null() {
    let p = plano("DELETE FROM s.t WHERE x IS NULL");
    assert_eq!(
        p,
        Statement::Delete {
            table: TableName::qualified("s", "t"),
            filter: Some(Expr::IsNull {
                expr: Box::new(Expr::Column("x".into())),
                negated: false,
            }),
        }
    );
}

#[test]
fn delete_sem_where_apaga_tudo_no_plano() {
    assert_eq!(
        plano("DELETE FROM t"),
        Statement::Delete {
            table: TableName::unqualified("t"),
            filter: None,
        }
    );
}

#[test]
fn recusas_viram_0a000() {
    for sql in [
        "UPDATE t SET a = 1 RETURNING a LIMIT 1",
        "UPDATE t x SET a = 1",
        "UPDATE t SET (a, b) = (1, 2)",
        "DELETE FROM t USING u",
        "UPDATE t SET n = n * 2",
    ] {
        assert_eq!(erro(sql), "0A000", "sql: {sql}");
    }
}

#[test]
fn coluna_repetida_no_set_da_42601() {
    assert_eq!(erro("UPDATE t SET a = 1, a = 2"), "42601");
}

#[test]
fn returning_vira_envelope_do_comando() {
    let p = plano("DELETE FROM t WHERE id = 1 RETURNING id, nome AS n");
    match p {
        Statement::Returning { stmt, items } => {
            assert!(matches!(*stmt, Statement::Delete { .. }));
            assert_eq!(items.len(), 2);
        }
        outro => panic!("esperava Returning, veio {outro:?}"),
    }
}
