//! Etapa 1 das transações: duas sessões sobre o mesmo banco, com cópia por `BEGIN`.

use mirage_core::{
    Column, DataType, Database, Expr, Select, SelectItem, Session, Statement, TableName, Value,
    execute,
};

fn create(db: &mut Database, s: &mut Session) {
    execute(
        db,
        s,
        Statement::CreateTable {
            name: TableName::unqualified("t"),
            columns: vec![
                Column {
                    primary_key: true,
                    ..Column::new("id", DataType::Int4, true)
                },
                Column::new("nome", DataType::Text, false),
            ],
            uniques: Vec::new(),
            fks: Vec::new(),
            if_not_exists: false,
        },
    )
    .unwrap();
}

fn insert(db: &mut Database, s: &mut Session, id: i32) -> Result<(), &'static str> {
    execute(
        db,
        s,
        Statement::Insert {
            table: TableName::unqualified("t"),
            columns: None,
            rows: vec![vec![
                Expr::Literal(Value::Int4(id)),
                Expr::Literal(Value::Text("x".into())),
            ]],
            on_conflict: None,
        },
    )
    .map(|_| ())
    .map_err(|e| e.code())
}

fn ids(db: &mut Database, s: &mut Session) -> Result<Vec<i32>, &'static str> {
    let r = execute(
        db,
        s,
        Statement::Select(
            Select {
                from_alias: None,
                from_sub: None,
                joins: Vec::new(),
                group_by: Vec::new(),
                having: None,
                distinct: None,
                from: Some(TableName::unqualified("t")),
                projection: vec![SelectItem::Wildcard],
                filter: None,
                order_by: vec![],
                limit: None,
                offset: None,
            }
            .into(),
        ),
    )
    .map_err(|e| e.code())?;
    Ok(r.rows
        .iter()
        .map(|row| match row[0] {
            Value::Int4(n) => n,
            _ => panic!("id inesperado"),
        })
        .collect())
}

fn tag(db: &mut Database, s: &mut Session, stmt: Statement) -> String {
    execute(db, s, stmt).unwrap().command_tag
}

#[test]
fn transaction_writes_visible_to_others_only_after_commit() {
    let mut db = Database::new();
    let (mut s1, mut s2) = (Session::new(), Session::new());
    create(&mut db, &mut s1);
    assert_eq!(tag(&mut db, &mut s1, Statement::Begin), "BEGIN");
    insert(&mut db, &mut s1, 1).unwrap();
    assert_eq!(ids(&mut db, &mut s1).unwrap(), vec![1]);
    assert!(ids(&mut db, &mut s2).unwrap().is_empty());
    assert_eq!(tag(&mut db, &mut s1, Statement::Commit), "COMMIT");
    assert_eq!(ids(&mut db, &mut s2).unwrap(), vec![1]);
}

#[test]
fn rollback_undoes_inserts_and_create_table() {
    let mut db = Database::new();
    let mut s = Session::new();
    create(&mut db, &mut s);
    tag(&mut db, &mut s, Statement::Begin);
    insert(&mut db, &mut s, 1).unwrap();
    execute(
        &mut db,
        &mut s,
        Statement::CreateTable {
            name: TableName::unqualified("u"),
            columns: vec![Column::new("a", DataType::Int4, false)],
            uniques: Vec::new(),
            fks: Vec::new(),
            if_not_exists: false,
        },
    )
    .unwrap();
    assert_eq!(tag(&mut db, &mut s, Statement::Rollback), "ROLLBACK");
    assert!(ids(&mut db, &mut s).unwrap().is_empty());
    assert!(
        db.table(&TableName::unqualified("u"), &["public".into()])
            .is_err()
    );
}

#[test]
fn error_inside_transaction_aborts_until_rollback() {
    let mut db = Database::new();
    let mut s = Session::new();
    create(&mut db, &mut s);
    insert(&mut db, &mut s, 1).unwrap();
    tag(&mut db, &mut s, Statement::Begin);
    insert(&mut db, &mut s, 2).unwrap();
    // Chave repetida: 23505, e a transação entra em estado de erro.
    assert_eq!(insert(&mut db, &mut s, 1), Err("23505"));
    assert_eq!(ids(&mut db, &mut s), Err("25P02"));
    assert_eq!(insert(&mut db, &mut s, 3), Err("25P02"));
    // COMMIT numa transação abortada desfaz e responde ROLLBACK.
    assert_eq!(tag(&mut db, &mut s, Statement::Commit), "ROLLBACK");
    assert_eq!(ids(&mut db, &mut s).unwrap(), vec![1]);
    assert!(!s.in_transaction());
}

#[test]
fn concurrent_commit_raises_40001_and_keeps_other_write() {
    let mut db = Database::new();
    let (mut s1, mut s2) = (Session::new(), Session::new());
    create(&mut db, &mut s1);
    tag(&mut db, &mut s1, Statement::Begin);
    insert(&mut db, &mut s1, 1).unwrap();
    // Outra sessão escreve em autocommit enquanto a primeira transação está aberta.
    insert(&mut db, &mut s2, 2).unwrap();
    assert_eq!(
        execute(&mut db, &mut s1, Statement::Commit)
            .unwrap_err()
            .code(),
        "40001"
    );
    assert!(!s1.in_transaction());
    assert_eq!(ids(&mut db, &mut s2).unwrap(), vec![2]);
}

#[test]
fn repeated_begin_and_commit_without_transaction_only_return_tag() {
    let mut db = Database::new();
    let mut s = Session::new();
    create(&mut db, &mut s);
    assert_eq!(tag(&mut db, &mut s, Statement::Commit), "COMMIT");
    assert_eq!(tag(&mut db, &mut s, Statement::Rollback), "ROLLBACK");
    tag(&mut db, &mut s, Statement::Begin);
    insert(&mut db, &mut s, 7).unwrap();
    assert_eq!(tag(&mut db, &mut s, Statement::Begin), "BEGIN");
    // O segundo BEGIN não reabriu a transação: a escrita de antes continua nela.
    assert_eq!(ids(&mut db, &mut s).unwrap(), vec![7]);
}
