//! DROP TABLE no executor: remoção, IF EXISTS, atomicidade da lista e espaço de schema.

use mirage_core::{Column, DataType, Database, Session, Statement, TableName, execute};

fn criar(db: &mut Database, s: &mut Session, nome: &str) {
    execute(
        db,
        s,
        Statement::CreateTable {
            name: TableName::unqualified(nome),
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
    nomes: &[&str],
    if_exists: bool,
) -> Result<String, &'static str> {
    execute(
        db,
        s,
        Statement::DropTable {
            names: nomes.iter().map(|n| TableName::unqualified(*n)).collect(),
            if_exists,
            cascade: false,
        },
    )
    .map(|r| r.command_tag)
    .map_err(|e| e.code())
}

#[test]
fn drop_remove_a_tabela_e_devolve_a_tag_drop_table() {
    let mut db = Database::new();
    let mut s = Session::new();
    criar(&mut db, &mut s, "a");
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
fn nome_inexistente_sem_if_exists_nao_remove_nenhuma_da_lista() {
    let mut db = Database::new();
    let mut s = Session::new();
    criar(&mut db, &mut s, "a");
    criar(&mut db, &mut s, "b");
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
fn if_exists_ignora_o_inexistente_e_remove_o_resto() {
    let mut db = Database::new();
    let mut s = Session::new();
    criar(&mut db, &mut s, "a");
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
fn drop_libera_o_nome_para_nova_tabela() {
    let mut db = Database::new();
    let mut s = Session::new();
    criar(&mut db, &mut s, "a");
    drop_tables(&mut db, &mut s, &["a"], false).unwrap();
    criar(&mut db, &mut s, "a");
    assert!(
        db.table(&TableName::unqualified("a"), &["public".into()])
            .is_ok()
    );
}

#[test]
fn drop_de_tabela_em_transacao_so_vale_no_commit() {
    let mut db = Database::new();
    let mut s1 = Session::new();
    criar(&mut db, &mut s1, "a");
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
