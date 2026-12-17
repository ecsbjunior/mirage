//! Etapa 9: parâmetros `$n` em UPDATE e DELETE: tipos inferidos, bind e contagem.

use mirage_core::{
    CmpOp, Column, DataType, Database, Expr, Session, Statement, TableName, Value, bind, execute,
    prepare,
};

fn banco() -> (Database, Session) {
    let mut db = Database::new();
    let mut s = Session::new();
    execute(
        &mut db,
        &mut s,
        Statement::CreateTable {
            name: TableName::unqualified("p"),
            columns: vec![
                Column {
                    primary_key: true,
                    ..Column::new("id", DataType::Int4, true)
                },
                Column::new("nome", DataType::Text, false),
                Column::new("nota", DataType::Float8, false),
            ],
            uniques: Vec::new(),
            fks: Vec::new(),
            if_not_exists: false,
        },
    )
    .unwrap();
    (db, s)
}

fn param(n: usize) -> Expr {
    Expr::Param(n)
}

fn id_igual(n: usize) -> Expr {
    Expr::Compare {
        op: CmpOp::Eq,
        left: Box::new(Expr::Column("id".into())),
        right: Box::new(param(n)),
    }
}

#[test]
fn update_infere_tipos_das_colunas_alvo_e_do_where() {
    let (db, s) = banco();
    let stmt = Statement::Update {
        table: TableName::unqualified("p"),
        assignments: vec![("nome".into(), param(1)), ("nota".into(), param(2))],
        filter: Some(id_igual(3)),
        from: None,
    };
    let p = prepare(&db, &s, stmt, &[]).unwrap();
    assert_eq!(
        p.param_types,
        vec![DataType::Text, DataType::Float8, DataType::Int4]
    );
}

#[test]
fn update_com_bind_coage_o_valor_para_o_tipo_da_coluna() {
    let (mut db, mut s) = banco();
    execute(
        &mut db,
        &mut s,
        Statement::Insert {
            table: TableName::unqualified("p"),
            columns: None,
            rows: vec![vec![
                Expr::Literal(Value::Int4(10)),
                Expr::Literal(Value::Text("a".into())),
                Expr::Literal(Value::Float8(0.5)),
            ]],
            on_conflict: None,
        },
    )
    .unwrap();
    let stmt = Statement::Update {
        table: TableName::unqualified("p"),
        assignments: vec![("nome".into(), param(1)), ("nota".into(), param(2))],
        filter: Some(id_igual(3)),
        from: None,
    };
    let p = prepare(&db, &s, stmt, &[]).unwrap();
    // `nota` é float8: o inteiro 1 vira 1.0.
    let bound = bind(
        &p,
        vec![Value::Text("novo".into()), Value::Int4(1), Value::Int4(10)],
    )
    .unwrap();
    let r = execute(&mut db, &mut s, bound).unwrap();
    assert_eq!(r.command_tag, "UPDATE 1");
    let sel = Statement::Select(
        mirage_core::Select {
            from_alias: None,
            from_sub: None,
            joins: Vec::new(),
            group_by: Vec::new(),
            having: None,
            distinct: None,
            from: Some(TableName::unqualified("p")),
            projection: vec![mirage_core::SelectItem::Wildcard],
            filter: None,
            order_by: vec![],
            limit: None,
            offset: None,
        }
        .into(),
    );
    let rows = execute(&mut db, &mut s, sel).unwrap().rows;
    assert_eq!(
        rows,
        vec![vec![
            Value::Int4(10),
            Value::Text("novo".into()),
            Value::Float8(1.0)
        ]]
    );
}

#[test]
fn delete_infere_int4_no_where() {
    let (db, s) = banco();
    let stmt = Statement::Delete {
        table: TableName::unqualified("p"),
        filter: Some(id_igual(1)),
    };
    let p = prepare(&db, &s, stmt, &[]).unwrap();
    assert_eq!(p.param_types, vec![DataType::Int4]);
}

#[test]
fn quantidade_errada_de_valores_da_08p01() {
    let (db, s) = banco();
    let stmt = Statement::Delete {
        table: TableName::unqualified("p"),
        filter: Some(id_igual(1)),
    };
    let p = prepare(&db, &s, stmt, &[]).unwrap();
    assert_eq!(bind(&p, vec![]).unwrap_err().code(), "08P01");
}

#[test]
fn describe_checa_update_estaticamente() {
    let (db, s) = banco();
    let stmt = Statement::Update {
        table: TableName::unqualified("p"),
        assignments: vec![("nada".into(), param(1))],
        filter: None,
        from: None,
    };
    let err = mirage_core::describe(&db, &s, &stmt).unwrap_err();
    assert_eq!(err.code(), "42703");
    let ok = Statement::Delete {
        table: TableName::unqualified("p"),
        filter: Some(id_igual(1)),
    };
    assert!(mirage_core::describe(&db, &s, &ok).unwrap().is_empty());
}
