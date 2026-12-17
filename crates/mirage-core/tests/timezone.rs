//! Fuso da sessão com parâmetros: `set_config('TimeZone', $1, false)`, como o pool do Nimbus faz.

use mirage_core::{Database, Expr, Session, Statement, Value, bind, execute, prepare};

#[test]
fn set_config_with_params_sets_tz() {
    let mut db = Database::new();
    let mut s = Session::new();
    let stmt = Statement::SetConfig {
        name: Expr::Literal(Value::Text("TimeZone".into())),
        value: Expr::Param(1),
        local: Expr::Literal(Value::Bool(false)),
    };
    let p = prepare(&db, &s, stmt, &[]).unwrap();
    let bound = bind(&p, vec![Value::Text("america/sao_paulo".into())]).unwrap();
    let r = execute(&mut db, &mut s, bound).unwrap();
    assert_eq!(r.rows, vec![vec![Value::Text("America/Sao_Paulo".into())]]);
    assert_eq!(s.guc("TimeZone").unwrap(), "America/Sao_Paulo");
}

#[test]
fn set_config_with_invalid_tz_fails_with_22023() {
    let mut db = Database::new();
    let mut s = Session::new();
    let stmt = Statement::SetConfig {
        name: Expr::Literal(Value::Text("TimeZone".into())),
        value: Expr::Param(1),
        local: Expr::Literal(Value::Bool(false)),
    };
    let p = prepare(&db, &s, stmt, &[]).unwrap();
    let bound = bind(&p, vec![Value::Text("Foo/Bar".into())]).unwrap();
    let err = execute(&mut db, &mut s, bound).unwrap_err();
    assert_eq!(err.code(), "22023");
    assert_eq!(s.guc("TimeZone").unwrap(), "UTC");
}
