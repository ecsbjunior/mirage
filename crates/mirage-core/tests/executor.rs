use mirage_core::{
    CmpOp, Column, DataType, Database, Expr, OrderBy, Select, SelectItem, Session, Statement,
    TableName, Value, execute,
};

fn col(name: &str, ty: DataType, not_null: bool) -> Column {
    Column::new(name, ty, not_null)
}

fn users() -> Statement {
    Statement::CreateTable {
        name: TableName::unqualified("usuarios"),
        columns: vec![
            col("id", DataType::Int4, true),
            col("nome", DataType::Text, false),
            col("ativo", DataType::Bool, false),
        ],
        uniques: Vec::new(),
        fks: Vec::new(),
        if_not_exists: false,
    }
}

fn insert(rows: Vec<Vec<Value>>) -> Statement {
    let rows = rows
        .into_iter()
        .map(|r| r.into_iter().map(Expr::Literal).collect())
        .collect();
    Statement::Insert {
        table: TableName::unqualified("usuarios"),
        columns: None,
        rows,
        on_conflict: None,
    }
}

fn text(s: &str) -> Value {
    Value::Text(s.into())
}

fn select_all(from: TableName) -> Select {
    Select {
        from_alias: None,
        from_sub: None,
        joins: Vec::new(),
        group_by: Vec::new(),
        having: None,
        distinct: None,
        from: Some(from),
        projection: vec![SelectItem::Wildcard],
        filter: None,
        order_by: vec![],
        limit: None,
        offset: None,
    }
}

#[test]
fn testable_criterion_flow() {
    let mut db = Database::new();
    let mut s = Session::new();
    execute(
        &mut db,
        &mut s,
        Statement::CreateSchema {
            name: "teste_1".into(),
            if_not_exists: false,
        },
    )
    .unwrap();
    execute(
        &mut db,
        &mut s,
        Statement::CreateSchema {
            name: "teste_2".into(),
            if_not_exists: false,
        },
    )
    .unwrap();
    execute(
        &mut db,
        &mut s,
        Statement::SetSearchPath(vec!["teste_1".into()]),
    )
    .unwrap();
    execute(&mut db, &mut s, users()).unwrap();

    let ins = execute(
        &mut db,
        &mut s,
        insert(vec![
            vec![Value::Int4(1), text("Ana"), Value::Bool(true)],
            vec![Value::Int4(2), Value::Null, Value::Bool(false)],
        ]),
    )
    .unwrap();
    assert_eq!(ins.command_tag, "INSERT 0 2");

    // WHERE ativo = true, com projeção de id e nome.
    let filtered = execute(
        &mut db,
        &mut s,
        Statement::Select(
            Select {
                from_alias: None,
                from_sub: None,
                joins: Vec::new(),
                group_by: Vec::new(),
                having: None,
                distinct: None,
                from: Some(TableName::unqualified("usuarios")),
                projection: vec![
                    SelectItem::Expr {
                        expr: Expr::Column("id".into()),
                        alias: None,
                    },
                    SelectItem::Expr {
                        expr: Expr::Column("nome".into()),
                        alias: None,
                    },
                ],
                filter: Some(Expr::Compare {
                    op: CmpOp::Eq,
                    left: Box::new(Expr::Column("ativo".into())),
                    right: Box::new(Expr::Literal(Value::Bool(true))),
                }),
                order_by: vec![],
                limit: None,
                offset: None,
            }
            .into(),
        ),
    )
    .unwrap();
    assert_eq!(filtered.rows, vec![vec![Value::Int4(1), text("Ana")]]);

    // Nome qualificado enxerga as 2 linhas.
    let all = execute(
        &mut db,
        &mut s,
        Statement::Select(select_all(TableName::qualified("teste_1", "usuarios")).into()),
    )
    .unwrap();
    assert_eq!(all.rows.len(), 2);
    assert_eq!(all.command_tag, "SELECT 2");

    // teste_2 não enxerga usuarios sem qualificação.
    execute(
        &mut db,
        &mut s,
        Statement::SetSearchPath(vec!["teste_2".into()]),
    )
    .unwrap();
    let err = execute(
        &mut db,
        &mut s,
        Statement::Select(select_all(TableName::unqualified("usuarios")).into()),
    )
    .unwrap_err();
    assert_eq!(err.code(), "42P01");

    // DROP SCHEMA CASCADE remove o schema e as tabelas dele.
    execute(
        &mut db,
        &mut s,
        Statement::DropSchema {
            name: "teste_1".into(),
            if_exists: false,
            cascade: true,
        },
    )
    .unwrap();
    assert!(db.schema("teste_1").is_none());
}

#[test]
fn drop_schema_restrict_with_tables_raises_2bp01() {
    let mut db = Database::new();
    let mut s = Session::new();
    execute(&mut db, &mut s, users()).unwrap();
    let err = execute(
        &mut db,
        &mut s,
        Statement::DropSchema {
            name: "public".into(),
            if_exists: false,
            cascade: false,
        },
    )
    .unwrap_err();
    assert_eq!(err.code(), "2BP01");
}

#[test]
fn duplicate_create_table_raises_42p07_and_if_not_exists_ignores() {
    let mut db = Database::new();
    let mut s = Session::new();
    execute(&mut db, &mut s, users()).unwrap();
    assert_eq!(
        execute(&mut db, &mut s, users()).unwrap_err().code(),
        "42P07"
    );
    let ok = Statement::CreateTable {
        name: TableName::unqualified("usuarios"),
        columns: vec![],
        uniques: Vec::new(),
        fks: Vec::new(),
        if_not_exists: true,
    };
    assert!(execute(&mut db, &mut s, ok).is_ok());
}

#[test]
fn duplicate_schema_raises_42p06() {
    let mut db = Database::new();
    let mut s = Session::new();
    let err = execute(
        &mut db,
        &mut s,
        Statement::CreateSchema {
            name: "public".into(),
            if_not_exists: false,
        },
    )
    .unwrap_err();
    assert_eq!(err.code(), "42P06");
}

#[test]
fn not_null_raises_23502_and_insert_is_atomic() {
    let mut db = Database::new();
    let mut s = Session::new();
    execute(&mut db, &mut s, users()).unwrap();
    let err = execute(
        &mut db,
        &mut s,
        insert(vec![
            vec![Value::Int4(1), text("ok"), Value::Bool(true)],
            vec![Value::Null, text("sem id"), Value::Bool(true)],
        ]),
    )
    .unwrap_err();
    assert_eq!(err.code(), "23502");
    let empty = execute(
        &mut db,
        &mut s,
        Statement::Select(select_all(TableName::unqualified("usuarios")).into()),
    )
    .unwrap();
    assert!(empty.rows.is_empty(), "nenhuma linha deve ser inserida");
}

#[test]
fn incompatible_type_in_insert_raises_error() {
    let mut db = Database::new();
    let mut s = Session::new();
    execute(&mut db, &mut s, users()).unwrap();
    let err = execute(
        &mut db,
        &mut s,
        insert(vec![vec![text("abc"), text("x"), Value::Bool(true)]]),
    )
    .unwrap_err();
    assert_eq!(err.code(), "22P02");
    let err = execute(
        &mut db,
        &mut s,
        insert(vec![vec![
            Value::Int8(i64::MAX),
            text("x"),
            Value::Bool(true),
        ]]),
    )
    .unwrap_err();
    assert_eq!(err.code(), "22003");
}

#[test]
fn insert_with_column_list_fills_null() {
    let mut db = Database::new();
    let mut s = Session::new();
    execute(&mut db, &mut s, users()).unwrap();
    execute(
        &mut db,
        &mut s,
        Statement::Insert {
            table: TableName::unqualified("usuarios"),
            columns: Some(vec!["id".into()]),
            rows: vec![vec![Expr::Literal(Value::Int4(7))]],
            on_conflict: None,
        },
    )
    .unwrap();
    let r = execute(
        &mut db,
        &mut s,
        Statement::Select(select_all(TableName::unqualified("usuarios")).into()),
    )
    .unwrap();
    assert_eq!(r.rows, vec![vec![Value::Int4(7), Value::Null, Value::Null]]);
}

#[test]
fn where_with_null_returns_no_rows() {
    let mut db = Database::new();
    let mut s = Session::new();
    execute(&mut db, &mut s, users()).unwrap();
    execute(
        &mut db,
        &mut s,
        insert(vec![vec![Value::Int4(1), text("Ana"), Value::Bool(true)]]),
    )
    .unwrap();
    let r = execute(
        &mut db,
        &mut s,
        Statement::Select(
            Select {
                from_alias: None,
                from_sub: None,
                joins: Vec::new(),
                group_by: Vec::new(),
                having: None,
                distinct: None,
                from: Some(TableName::unqualified("usuarios")),
                projection: vec![SelectItem::Wildcard],
                filter: Some(Expr::Compare {
                    op: CmpOp::Eq,
                    left: Box::new(Expr::Column("nome".into())),
                    right: Box::new(Expr::Literal(Value::Null)),
                }),
                order_by: vec![],
                limit: None,
                offset: None,
            }
            .into(),
        ),
    )
    .unwrap();
    assert!(r.rows.is_empty());
}

#[test]
fn order_by_puts_null_last_in_asc_and_first_in_desc() {
    let mut db = Database::new();
    let mut s = Session::new();
    execute(&mut db, &mut s, users()).unwrap();
    execute(
        &mut db,
        &mut s,
        insert(vec![
            vec![Value::Int4(1), Value::Null, Value::Bool(true)],
            vec![Value::Int4(2), text("b"), Value::Bool(true)],
            vec![Value::Int4(3), text("a"), Value::Bool(true)],
        ]),
    )
    .unwrap();
    let mut sort = |desc: bool| {
        let r = execute(
            &mut db,
            &mut s,
            Statement::Select(
                Select {
                    from_alias: None,
                    from_sub: None,
                    joins: Vec::new(),
                    group_by: Vec::new(),
                    having: None,
                    distinct: None,
                    from: Some(TableName::unqualified("usuarios")),
                    projection: vec![SelectItem::Expr {
                        expr: Expr::Column("id".into()),
                        alias: None,
                    }],
                    filter: None,
                    order_by: vec![OrderBy {
                        expr: Expr::Column("nome".into()),
                        desc,
                    }],
                    limit: None,
                    offset: None,
                }
                .into(),
            ),
        )
        .unwrap();
        r.rows
            .into_iter()
            .map(|row| row[0].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        sort(false),
        vec![Value::Int4(3), Value::Int4(2), Value::Int4(1)]
    );
    assert_eq!(
        sort(true),
        vec![Value::Int4(1), Value::Int4(2), Value::Int4(3)]
    );
}

#[test]
fn limit_and_offset_window_the_result() {
    let mut db = Database::new();
    let mut s = Session::new();
    execute(&mut db, &mut s, users()).unwrap();
    let rows = (1..=5)
        .map(|i| vec![Value::Int4(i), Value::Null, Value::Bool(true)])
        .collect();
    execute(&mut db, &mut s, insert(rows)).unwrap();
    let r = execute(
        &mut db,
        &mut s,
        Statement::Select(
            Select {
                from_alias: None,
                from_sub: None,
                joins: Vec::new(),
                group_by: Vec::new(),
                having: None,
                distinct: None,
                from: Some(TableName::unqualified("usuarios")),
                projection: vec![SelectItem::Expr {
                    expr: Expr::Column("id".into()),
                    alias: None,
                }],
                filter: None,
                order_by: vec![],
                limit: Some(Expr::Literal(Value::Int4(2))),
                offset: Some(Expr::Literal(Value::Int4(1))),
            }
            .into(),
        ),
    )
    .unwrap();
    assert_eq!(r.rows, vec![vec![Value::Int4(2)], vec![Value::Int4(3)]]);
}

#[test]
fn select_without_from_evaluates_expression() {
    let mut db = Database::new();
    let mut s = Session::new();
    let r = execute(
        &mut db,
        &mut s,
        Statement::Select(
            Select {
                from_alias: None,
                from_sub: None,
                joins: Vec::new(),
                group_by: Vec::new(),
                having: None,
                distinct: None,
                from: None,
                projection: vec![SelectItem::Expr {
                    expr: Expr::Literal(Value::Int4(1)),
                    alias: Some("um".into()),
                }],
                filter: None,
                order_by: vec![],
                limit: None,
                offset: None,
            }
            .into(),
        ),
    )
    .unwrap();
    assert_eq!(r.columns[0].name, "um");
    assert_eq!(r.rows, vec![vec![Value::Int4(1)]]);
}

#[test]
fn missing_column_raises_42703() {
    let mut db = Database::new();
    let mut s = Session::new();
    execute(&mut db, &mut s, users()).unwrap();
    let err = execute(
        &mut db,
        &mut s,
        Statement::Select(
            Select {
                from_alias: None,
                from_sub: None,
                joins: Vec::new(),
                group_by: Vec::new(),
                having: None,
                distinct: None,
                from: Some(TableName::unqualified("usuarios")),
                projection: vec![SelectItem::Expr {
                    expr: Expr::Column("nao_existe".into()),
                    alias: None,
                }],
                filter: None,
                order_by: vec![],
                limit: None,
                offset: None,
            }
            .into(),
        ),
    )
    .unwrap_err();
    assert_eq!(err.code(), "42703");
}

#[test]
fn hundred_thousand_rows_come_back_in_insert_order() {
    let mut db = Database::new();
    let mut s = Session::new();
    execute(&mut db, &mut s, users()).unwrap();
    let rows = (0..100_000)
        .map(|i| vec![Value::Int4(i), Value::Null, Value::Bool(true)])
        .collect();
    let n = execute(&mut db, &mut s, insert(rows)).unwrap();
    assert_eq!(n.command_tag, "INSERT 0 100000");
    let r = execute(
        &mut db,
        &mut s,
        Statement::Select(select_all(TableName::unqualified("usuarios")).into()),
    )
    .unwrap();
    assert_eq!(r.rows.len(), 100_000);
    assert!(r.rows.windows(2).all(|w| w[0][0] != w[1][0]));
    assert_eq!(r.rows[99_999][0], Value::Int4(99_999));
}

// ---- Chave primária com índice ----

fn table_with_key(name: &str, pk: Column, others: Vec<Column>) -> Statement {
    let mut columns = vec![pk];
    columns.extend(others);
    Statement::CreateTable {
        name: TableName::unqualified(name),
        columns,
        uniques: Vec::new(),
        fks: Vec::new(),
        if_not_exists: false,
    }
}

fn key_int4() -> Column {
    Column {
        primary_key: true,
        ..Column::new("id", DataType::Int4, true)
    }
}

fn insert_rows(
    db: &mut Database,
    s: &mut Session,
    name: &str,
    rows: Vec<Vec<Value>>,
) -> Result<(), &'static str> {
    let rows = rows
        .into_iter()
        .map(|r| r.into_iter().map(Expr::Literal).collect())
        .collect();
    let stmt = Statement::Insert {
        table: TableName::unqualified(name),
        columns: None,
        rows,
        on_conflict: None,
    };
    execute(db, s, stmt).map(|_| ()).map_err(|e| e.code())
}

fn count(db: &mut Database, s: &mut Session, name: &str) -> usize {
    execute(
        db,
        s,
        Statement::Select(select_all(TableName::unqualified(name)).into()),
    )
    .unwrap()
    .rows
    .len()
}

#[test]
fn duplicate_in_same_batch_raises_23505_and_writes_nothing() {
    let mut db = Database::new();
    let mut s = Session::new();
    execute(
        &mut db,
        &mut s,
        table_with_key("t", key_int4(), vec![col("n", DataType::Text, false)]),
    )
    .unwrap();
    let batch = vec![
        vec![Value::Int4(1), text("a")],
        vec![Value::Int4(2), text("b")],
        vec![Value::Int4(1), text("c")],
    ];
    assert_eq!(insert_rows(&mut db, &mut s, "t", batch), Err("23505"));
    assert_eq!(count(&mut db, &mut s, "t"), 0);
}

#[test]
fn duplicate_against_existing_row_raises_23505() {
    let mut db = Database::new();
    let mut s = Session::new();
    execute(&mut db, &mut s, table_with_key("t", key_int4(), vec![])).unwrap();
    insert_rows(&mut db, &mut s, "t", vec![vec![Value::Int4(1)]]).unwrap();
    assert_eq!(
        insert_rows(&mut db, &mut s, "t", vec![vec![Value::Int4(1)]]),
        Err("23505")
    );
    assert_eq!(count(&mut db, &mut s, "t"), 1);
}

#[test]
fn batch_failing_midway_leaves_no_orphan_key_in_index() {
    let mut db = Database::new();
    let mut s = Session::new();
    execute(&mut db, &mut s, table_with_key("t", key_int4(), vec![])).unwrap();
    // A terceira linha repete a primeira: o lote inteiro falha.
    let batch = vec![
        vec![Value::Int4(1)],
        vec![Value::Int4(2)],
        vec![Value::Int4(1)],
    ];
    assert_eq!(insert_rows(&mut db, &mut s, "t", batch), Err("23505"));
    // A chave 2 não pode ter ficado no índice: inseri-la de novo funciona.
    insert_rows(
        &mut db,
        &mut s,
        "t",
        vec![vec![Value::Int4(2)], vec![Value::Int4(1)]],
    )
    .unwrap();
    assert_eq!(count(&mut db, &mut s, "t"), 2);
}

#[test]
fn int8_and_text_keys_also_detect_duplicates() {
    let mut db = Database::new();
    let mut s = Session::new();
    let int8 = Column {
        primary_key: true,
        ..Column::new("id", DataType::Int8, true)
    };
    execute(&mut db, &mut s, table_with_key("i", int8, vec![])).unwrap();
    insert_rows(&mut db, &mut s, "i", vec![vec![Value::Int8(9_000_000_000)]]).unwrap();
    assert_eq!(
        insert_rows(&mut db, &mut s, "i", vec![vec![Value::Int8(9_000_000_000)]]),
        Err("23505")
    );

    let key_column = Column {
        primary_key: true,
        ..Column::new("codigo", DataType::Text, true)
    };
    execute(&mut db, &mut s, table_with_key("x", key_column, vec![])).unwrap();
    insert_rows(&mut db, &mut s, "x", vec![vec![text("ab")]]).unwrap();
    assert_eq!(
        insert_rows(&mut db, &mut s, "x", vec![vec![text("ab")]]),
        Err("23505")
    );
    insert_rows(&mut db, &mut s, "x", vec![vec![text("ac")]]).unwrap();
}

#[test]
fn serial_key_advances_and_detects_manual_duplicate() {
    let mut db = Database::new();
    let mut s = Session::new();
    let serial = Column {
        primary_key: true,
        serial_next: Some(1),
        ..Column::new("id", DataType::Int4, true)
    };
    execute(
        &mut db,
        &mut s,
        table_with_key("s", serial, vec![col("n", DataType::Text, false)]),
    )
    .unwrap();
    // Sem id: o serial gera 1, 2, ...
    let ins = |name: &str| Statement::Insert {
        table: TableName::unqualified("s"),
        columns: Some(vec!["n".into()]),
        rows: vec![vec![Expr::Literal(text(name))]],
        on_conflict: None,
    };
    execute(&mut db, &mut s, ins("a")).unwrap();
    execute(&mut db, &mut s, ins("b")).unwrap();
    // Inserir o id 3 à mão colide com o que o serial vai gerar a seguir.
    insert_rows(
        &mut db,
        &mut s,
        "s",
        vec![vec![Value::Int4(3), text("manual")]],
    )
    .unwrap();
    assert_eq!(count(&mut db, &mut s, "s"), 3);
    let err = execute(&mut db, &mut s, ins("c"));
    // O serial gerou 3 e a chave já existe: 23505, como no Postgres.
    assert_eq!(err.unwrap_err().code(), "23505");
}

/// Duas tabelas com as mesmas linhas, uma com chave primária e outra sem: as consultas por
/// igualdade têm de dar o mesmo resultado nas duas.
fn tables_with_and_without_key() -> (Database, Session) {
    let mut db = Database::new();
    let mut s = Session::new();
    let with = Statement::CreateTable {
        name: TableName::unqualified("com"),
        columns: vec![key_int4(), col("nome", DataType::Text, false)],
        uniques: Vec::new(),
        fks: Vec::new(),
        if_not_exists: false,
    };
    let without = Statement::CreateTable {
        name: TableName::unqualified("sem"),
        columns: vec![
            col("id", DataType::Int4, false),
            col("nome", DataType::Text, false),
        ],
        uniques: Vec::new(),
        fks: Vec::new(),
        if_not_exists: false,
    };
    execute(&mut db, &mut s, with).unwrap();
    execute(&mut db, &mut s, without).unwrap();
    let rows: Vec<Vec<Value>> = (1..=10)
        .map(|i| vec![Value::Int4(i), text(if i % 2 == 0 { "x" } else { "y" })])
        .collect();
    for name in ["com", "sem"] {
        insert_rows(&mut db, &mut s, name, rows.clone()).unwrap();
    }
    (db, s)
}

fn filter_rows(
    db: &mut Database,
    s: &mut Session,
    table: &str,
    filter: Expr,
) -> Result<Vec<Vec<Value>>, &'static str> {
    let mut select = select_all(TableName::unqualified(table));
    select.filter = Some(filter);
    execute(db, s, Statement::Select(select.into()))
        .map(|r| r.rows)
        .map_err(|e| e.code())
}

fn equal(a: Expr, b: Expr) -> Expr {
    Expr::Compare {
        op: CmpOp::Eq,
        left: Box::new(a),
        right: Box::new(b),
    }
}

fn column_id() -> Expr {
    Expr::Column("id".into())
}

fn lit(v: Value) -> Expr {
    Expr::Literal(v)
}

#[test]
fn key_lookup_returns_same_result_as_scan() {
    let cases: Vec<(&str, Expr)> = vec![
        ("id = 5", equal(column_id(), lit(Value::Int4(5)))),
        ("5 = id", equal(lit(Value::Int4(5)), column_id())),
        (
            "id = 5 AND nome = 'x'",
            Expr::And(
                Box::new(equal(column_id(), lit(Value::Int4(5)))),
                Box::new(equal(Expr::Column("nome".into()), lit(text("x")))),
            ),
        ),
        (
            "id = 5 AND nome = 'y' (não casa)",
            Expr::And(
                Box::new(equal(column_id(), lit(Value::Int4(5)))),
                Box::new(equal(Expr::Column("nome".into()), lit(text("y")))),
            ),
        ),
        ("id = NULL", equal(column_id(), lit(Value::Null))),
        (
            "id = 99999999999 (fora do int4)",
            equal(column_id(), lit(Value::Int8(9_999_999_999))),
        ),
        ("id = 1.0", equal(column_id(), lit(Value::Float8(1.0)))),
        ("id = 'abc'", equal(column_id(), lit(text("abc")))),
    ];
    for (label, filter) in cases {
        let (mut db, mut s) = tables_with_and_without_key();
        let with = filter_rows(&mut db, &mut s, "com", filter.clone());
        let without = filter_rows(&mut db, &mut s, "sem", filter);
        assert_eq!(with, without, "caso: {label}");
    }
}

#[test]
fn key_lookup_finds_row_and_returns_empty_without_key() {
    let (mut db, mut s) = tables_with_and_without_key();
    let found_any = filter_rows(
        &mut db,
        &mut s,
        "com",
        equal(column_id(), lit(Value::Int4(5))),
    )
    .unwrap();
    assert_eq!(found_any, vec![vec![Value::Int4(5), text("y")]]);
    let nothing = filter_rows(
        &mut db,
        &mut s,
        "com",
        equal(column_id(), lit(Value::Int4(42))),
    )
    .unwrap();
    assert!(nothing.is_empty());
    let null = filter_rows(&mut db, &mut s, "com", equal(column_id(), lit(Value::Null))).unwrap();
    assert!(null.is_empty());
}

fn delete(
    db: &mut Database,
    s: &mut Session,
    name: &str,
    filter: Option<Expr>,
) -> Result<String, &'static str> {
    execute(
        db,
        s,
        Statement::Delete {
            table: TableName::unqualified(name),
            filter,
        },
    )
    .map(|r| r.command_tag)
    .map_err(|e| e.code())
}

#[test]
fn delete_reports_row_count_in_tag() {
    let (mut db, mut s) = tables_with_and_without_key();
    let um = equal(column_id(), lit(Value::Int4(3)));
    assert_eq!(
        delete(&mut db, &mut s, "com", Some(um.clone())).unwrap(),
        "DELETE 1"
    );
    assert_eq!(
        delete(&mut db, &mut s, "com", Some(um)).unwrap(),
        "DELETE 0"
    );
    assert_eq!(delete(&mut db, &mut s, "sem", None).unwrap(), "DELETE 10");
    assert_eq!(count(&mut db, &mut s, "sem"), 0);
}

#[test]
fn delete_in_middle_keeps_order_of_the_rest() {
    let (mut db, mut s) = tables_with_and_without_key();
    let pairs = Expr::Compare {
        op: CmpOp::Eq,
        left: Box::new(Expr::Column("nome".into())),
        right: Box::new(lit(text("x"))),
    };
    assert_eq!(
        delete(&mut db, &mut s, "sem", Some(pairs)).unwrap(),
        "DELETE 5"
    );
    let remaining = filter_rows(&mut db, &mut s, "sem", Expr::Literal(Value::Bool(true))).unwrap();
    let ids: Vec<Value> = remaining.iter().map(|r| r[0].clone()).collect();
    assert_eq!(
        ids,
        vec![1, 3, 5, 7, 9]
            .into_iter()
            .map(Value::Int4)
            .collect::<Vec<_>>()
    );
}

#[test]
fn deleted_key_can_be_reinserted() {
    let (mut db, mut s) = tables_with_and_without_key();
    delete(
        &mut db,
        &mut s,
        "com",
        Some(equal(column_id(), lit(Value::Int4(4)))),
    )
    .unwrap();
    assert_eq!(
        filter_rows(
            &mut db,
            &mut s,
            "com",
            equal(column_id(), lit(Value::Int4(4)))
        )
        .unwrap(),
        Vec::<Vec<Value>>::new()
    );
    insert_rows(
        &mut db,
        &mut s,
        "com",
        vec![vec![Value::Int4(4), text("novo")]],
    )
    .unwrap();
    assert_eq!(
        filter_rows(
            &mut db,
            &mut s,
            "com",
            equal(column_id(), lit(Value::Int4(4)))
        )
        .unwrap(),
        vec![vec![Value::Int4(4), text("novo")]]
    );
    // E a chave que sobrou continua achando a linha certa, depois da renumeração.
    assert_eq!(
        filter_rows(
            &mut db,
            &mut s,
            "com",
            equal(column_id(), lit(Value::Int4(10)))
        )
        .unwrap(),
        vec![vec![Value::Int4(10), text("x")]]
    );
}

#[test]
fn delete_with_invalid_filter_raises_static_error() {
    let (mut db, mut s) = tables_with_and_without_key();
    let not_bool = Expr::Column("id".into());
    assert_eq!(delete(&mut db, &mut s, "com", Some(not_bool)), Err("42804"));
    assert_eq!(count(&mut db, &mut s, "com"), 10);
}

#[test]
fn update_reports_row_count_in_tag() {
    let (mut db, mut s) = tables_with_and_without_key();
    let change = |name: &str, filter: Option<Expr>| Statement::Update {
        table: TableName::unqualified(name),
        assignments: vec![("nome".into(), lit(text("z")))],
        filter,
        from: None,
    };
    let r = execute(
        &mut db,
        &mut s,
        change("com", Some(equal(column_id(), lit(Value::Int4(2))))),
    )
    .unwrap();
    assert_eq!(r.command_tag, "UPDATE 1");
    let r = execute(
        &mut db,
        &mut s,
        change("com", Some(equal(column_id(), lit(Value::Int4(99))))),
    )
    .unwrap();
    assert_eq!(r.command_tag, "UPDATE 0");
    let r = execute(&mut db, &mut s, change("sem", None)).unwrap();
    assert_eq!(r.command_tag, "UPDATE 10");
}
