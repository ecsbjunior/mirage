//! DROP TABLE no executor: remoção, IF EXISTS, atomicidade da lista e espaço de schema.

use mirage_core::{Column, DataType, Database, Session, Statement, TableName, execute};

fn create(db: &mut Database, s: &mut Session, name: &str) {
    execute(
        db,
        s,
        Statement::CreateTable {
            name: TableName::unqualified(name),
            columns: vec![Column::new("id", DataType::Int4, true)],
            uniques: Vec::new(),
            fks: Vec::new(),
            if_not_exists: false,
        },
    )
    .unwrap();
}

fn drop_tables(
    db: &mut Database,
    s: &mut Session,
    names: &[&str],
    if_exists: bool,
) -> Result<String, &'static str> {
    execute(
        db,
        s,
        Statement::DropTable {
            names: names.iter().map(|n| TableName::unqualified(*n)).collect(),
            if_exists,
            cascade: false,
        },
    )
    .map(|r| r.command_tag)
    .map_err(|e| e.code())
}

#[test]
fn drop_removes_table_and_returns_drop_table_tag() {
    let mut db = Database::new();
    let mut s = Session::new();
    create(&mut db, &mut s, "a");
    assert_eq!(
        drop_tables(&mut db, &mut s, &["a"], false),
        Ok("DROP TABLE".into())
    );
    assert!(
        db.table(&TableName::unqualified("a"), &["public".into()])
            .is_err()
    );
}

#[test]
fn missing_name_without_if_exists_removes_none_of_list() {
    let mut db = Database::new();
    let mut s = Session::new();
    create(&mut db, &mut s, "a");
    create(&mut db, &mut s, "b");
    assert_eq!(
        drop_tables(&mut db, &mut s, &["a", "nao_existe", "b"], false),
        Err("42P01")
    );
    assert!(
        db.table(&TableName::unqualified("a"), &["public".into()])
            .is_ok()
    );
    assert!(
        db.table(&TableName::unqualified("b"), &["public".into()])
            .is_ok()
    );
}

#[test]
fn if_exists_ignores_missing_and_removes_rest() {
    let mut db = Database::new();
    let mut s = Session::new();
    create(&mut db, &mut s, "a");
    assert_eq!(
        drop_tables(&mut db, &mut s, &["nao_existe", "a"], true),
        Ok("DROP TABLE".into())
    );
    assert!(
        db.table(&TableName::unqualified("a"), &["public".into()])
            .is_err()
    );
}

#[test]
fn drop_frees_name_for_new_table() {
    let mut db = Database::new();
    let mut s = Session::new();
    create(&mut db, &mut s, "a");
    drop_tables(&mut db, &mut s, &["a"], false).unwrap();
    create(&mut db, &mut s, "a");
    assert!(
        db.table(&TableName::unqualified("a"), &["public".into()])
            .is_ok()
    );
}

#[test]
fn drop_table_in_transaction_only_takes_effect_on_commit() {
    let mut db = Database::new();
    let mut s1 = Session::new();
    create(&mut db, &mut s1, "a");
    execute(&mut db, &mut s1, Statement::Begin).unwrap();
    drop_tables(&mut db, &mut s1, &["a"], false).unwrap();
    // Outra sessão ainda vê a tabela até o COMMIT.
    assert!(
        db.table(&TableName::unqualified("a"), &["public".into()])
            .is_ok()
    );
    execute(&mut db, &mut s1, Statement::Commit).unwrap();
    assert!(
        db.table(&TableName::unqualified("a"), &["public".into()])
            .is_err()
    );
}
