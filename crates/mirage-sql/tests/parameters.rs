//! Etapa 1: parâmetros `$n` no plano e no parser.

use mirage_core::{Database, Expr, Session, Statement, Value};
use mirage_sql::{execute, parse};

fn only_select(sql: &str) -> mirage_core::Select {
    match parse(sql).unwrap().pop().unwrap() {
        Statement::Select(s) => *s,
        other => panic!("esperava SELECT, veio {other:?}"),
    }
}

#[test]
fn params_in_where_are_translated() {
    let s = only_select("SELECT id FROM t WHERE id = $1");
    let Some(Expr::Compare { right, .. }) = s.filter else {
        panic!("WHERE não traduzido");
    };
    assert_eq!(*right, Expr::Param(1));
}

#[test]
fn params_in_values_are_translated() {
    match parse("INSERT INTO t VALUES ($1, $2)")
        .unwrap()
        .pop()
        .unwrap()
    {
        Statement::Insert { rows, .. } => {
            assert_eq!(rows, vec![vec![Expr::Param(1), Expr::Param(2)]]);
        }
        other => panic!("esperava INSERT, veio {other:?}"),
    }
}

#[test]
fn params_in_limit_and_offset_are_translated() {
    let s = only_select("SELECT id FROM t LIMIT $1 OFFSET $2");
    assert_eq!(s.limit, Some(Expr::Param(1)));
    assert_eq!(s.offset, Some(Expr::Param(2)));
}

#[test]
fn invalid_param_forms_raise_42601() {
    for sql in ["SELECT ?", "SELECT $0", "SELECT $abc"] {
        let err = parse(sql).unwrap_err();
        assert_eq!(err.code(), "42601", "{sql}");
    }
}

#[test]
fn params_without_value_raise_42p02_at_execution() {
    let mut db = Database::new();
    let mut s = Session::new();
    let err = execute(&mut db, &mut s, "SELECT $1").unwrap_err();
    assert_eq!(err.code(), "42P02");
}

#[test]
fn negative_limit_raises_2201w_and_negative_offset_2201x() {
    let mut db = Database::new();
    let mut s = Session::new();
    execute(
        &mut db,
        &mut s,
        "CREATE TABLE n (v int4); INSERT INTO n VALUES (1);",
    )
    .unwrap();
    let e = execute(&mut db, &mut s, "SELECT v FROM n LIMIT -1").unwrap_err();
    assert_eq!(e.code(), "2201W");
    let e = execute(&mut db, &mut s, "SELECT v FROM n OFFSET -1").unwrap_err();
    assert_eq!(e.code(), "2201X");
}

#[test]
fn integer_literal_fits_int4_or_becomes_int8() {
    assert_eq!(
        parse("SELECT 2147483647")
            .unwrap()
            .pop()
            .map(|s| match s {
                Statement::Select(sel) => sel.projection,
                _ => unreachable!(),
            })
            .unwrap()[0],
        mirage_core::SelectItem::Expr {
            expr: Expr::Literal(Value::Int4(2147483647)),
            alias: None
        }
    );
    assert_eq!(
        parse("SELECT 2147483648")
            .unwrap()
            .pop()
            .map(|s| match s {
                Statement::Select(sel) => sel.projection,
                _ => unreachable!(),
            })
            .unwrap()[0],
        mirage_core::SelectItem::Expr {
            expr: Expr::Literal(Value::Int8(2147483648)),
            alias: None
        }
    );
}
