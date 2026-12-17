use mirage_core::{
    CmpOp, Column, DataType, Database, Expr, OrderBy, Select, SelectItem, Session, Statement,
    TableName, Value, execute,
};

fn col(name: &str, ty: DataType, not_null: bool) -> Column {
    Column::new(name, ty, not_null)
}

fn usuarios() -> Statement {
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
fn fluxo_do_criterio_de_testavel() {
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
    execute(&mut db, &mut s, usuarios()).unwrap();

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
    let filtrado = execute(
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
    assert_eq!(filtrado.rows, vec![vec![Value::Int4(1), text("Ana")]]);

    // Nome qualificado enxerga as 2 linhas.
    let todas = execute(
        &mut db,
        &mut s,
        Statement::Select(select_all(TableName::qualified("teste_1", "usuarios")).into()),
    )
    .unwrap();
    assert_eq!(todas.rows.len(), 2);
    assert_eq!(todas.command_tag, "SELECT 2");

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
fn drop_schema_restrict_com_tabelas_gera_2bp01() {
    let mut db = Database::new();
    let mut s = Session::new();
    execute(&mut db, &mut s, usuarios()).unwrap();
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
fn create_table_duplicado_gera_42p07_e_if_not_exists_ignora() {
    let mut db = Database::new();
    let mut s = Session::new();
    execute(&mut db, &mut s, usuarios()).unwrap();
    assert_eq!(
        execute(&mut db, &mut s, usuarios()).unwrap_err().code(),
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
fn schema_duplicado_gera_42p06() {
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
fn not_null_gera_23502_e_insert_e_atomico() {
    let mut db = Database::new();
    let mut s = Session::new();
    execute(&mut db, &mut s, usuarios()).unwrap();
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
    let vazio = execute(
        &mut db,
        &mut s,
        Statement::Select(select_all(TableName::unqualified("usuarios")).into()),
    )
    .unwrap();
    assert!(vazio.rows.is_empty(), "nenhuma linha deve ser inserida");
}

#[test]
fn tipo_incompativel_no_insert_gera_erro() {
    let mut db = Database::new();
    let mut s = Session::new();
    execute(&mut db, &mut s, usuarios()).unwrap();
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
fn insert_com_lista_de_colunas_preenche_null() {
    let mut db = Database::new();
    let mut s = Session::new();
    execute(&mut db, &mut s, usuarios()).unwrap();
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
fn where_com_null_nao_retorna_linhas() {
    let mut db = Database::new();
    let mut s = Session::new();
    execute(&mut db, &mut s, usuarios()).unwrap();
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
fn order_by_coloca_null_por_ultimo_em_asc_e_primeiro_em_desc() {
    let mut db = Database::new();
    let mut s = Session::new();
    execute(&mut db, &mut s, usuarios()).unwrap();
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
    let mut ordenar = |desc: bool| {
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
        ordenar(false),
        vec![Value::Int4(3), Value::Int4(2), Value::Int4(1)]
    );
    assert_eq!(
        ordenar(true),
        vec![Value::Int4(1), Value::Int4(2), Value::Int4(3)]
    );
}

#[test]
fn limit_e_offset_janelam_o_resultado() {
    let mut db = Database::new();
    let mut s = Session::new();
    execute(&mut db, &mut s, usuarios()).unwrap();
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
fn select_sem_from_avalia_expressao() {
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
fn coluna_inexistente_gera_42703() {
    let mut db = Database::new();
    let mut s = Session::new();
    execute(&mut db, &mut s, usuarios()).unwrap();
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
fn cem_mil_linhas_voltam_em_ordem_de_insercao() {
    let mut db = Database::new();
    let mut s = Session::new();
    execute(&mut db, &mut s, usuarios()).unwrap();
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

fn tabela_com_chave(nome: &str, pk: Column, outras: Vec<Column>) -> Statement {
    let mut columns = vec![pk];
    columns.extend(outras);
    Statement::CreateTable {
        name: TableName::unqualified(nome),
        columns,
        uniques: Vec::new(),
        fks: Vec::new(),
        if_not_exists: false,
    }
}

fn chave_int4() -> Column {
    Column {
        primary_key: true,
        ..Column::new("id", DataType::Int4, true)
    }
}

fn inserir(
    db: &mut Database,
    s: &mut Session,
    nome: &str,
    linhas: Vec<Vec<Value>>,
) -> Result<(), &'static str> {
    let rows = linhas
        .into_iter()
        .map(|r| r.into_iter().map(Expr::Literal).collect())
        .collect();
    let stmt = Statement::Insert {
        table: TableName::unqualified(nome),
        columns: None,
        rows,
        on_conflict: None,
    };
    execute(db, s, stmt).map(|_| ()).map_err(|e| e.code())
}

fn contar(db: &mut Database, s: &mut Session, nome: &str) -> usize {
    execute(
        db,
        s,
        Statement::Select(select_all(TableName::unqualified(nome)).into()),
    )
    .unwrap()
    .rows
    .len()
}

#[test]
fn duplicata_no_mesmo_lote_da_23505_e_nao_grava_nada() {
    let mut db = Database::new();
    let mut s = Session::new();
    execute(
        &mut db,
        &mut s,
        tabela_com_chave("t", chave_int4(), vec![col("n", DataType::Text, false)]),
    )
    .unwrap();
    let lote = vec![
        vec![Value::Int4(1), text("a")],
        vec![Value::Int4(2), text("b")],
        vec![Value::Int4(1), text("c")],
    ];
    assert_eq!(inserir(&mut db, &mut s, "t", lote), Err("23505"));
    assert_eq!(contar(&mut db, &mut s, "t"), 0);
}

#[test]
fn duplicata_contra_linha_existente_da_23505() {
    let mut db = Database::new();
    let mut s = Session::new();
    execute(&mut db, &mut s, tabela_com_chave("t", chave_int4(), vec![])).unwrap();
    inserir(&mut db, &mut s, "t", vec![vec![Value::Int4(1)]]).unwrap();
    assert_eq!(
        inserir(&mut db, &mut s, "t", vec![vec![Value::Int4(1)]]),
        Err("23505")
    );
    assert_eq!(contar(&mut db, &mut s, "t"), 1);
}

#[test]
fn lote_que_falha_no_meio_nao_deixa_chave_orfa_no_indice() {
    let mut db = Database::new();
    let mut s = Session::new();
    execute(&mut db, &mut s, tabela_com_chave("t", chave_int4(), vec![])).unwrap();
    // A terceira linha repete a primeira: o lote inteiro falha.
    let lote = vec![
        vec![Value::Int4(1)],
        vec![Value::Int4(2)],
        vec![Value::Int4(1)],
    ];
    assert_eq!(inserir(&mut db, &mut s, "t", lote), Err("23505"));
    // A chave 2 não pode ter ficado no índice: inseri-la de novo funciona.
    inserir(
        &mut db,
        &mut s,
        "t",
        vec![vec![Value::Int4(2)], vec![Value::Int4(1)]],
    )
    .unwrap();
    assert_eq!(contar(&mut db, &mut s, "t"), 2);
}

#[test]
fn chave_int8_e_texto_tambem_detectam_duplicata() {
    let mut db = Database::new();
    let mut s = Session::new();
    let int8 = Column {
        primary_key: true,
        ..Column::new("id", DataType::Int8, true)
    };
    execute(&mut db, &mut s, tabela_com_chave("i", int8, vec![])).unwrap();
    inserir(&mut db, &mut s, "i", vec![vec![Value::Int8(9_000_000_000)]]).unwrap();
    assert_eq!(
        inserir(&mut db, &mut s, "i", vec![vec![Value::Int8(9_000_000_000)]]),
        Err("23505")
    );

    let texto = Column {
        primary_key: true,
        ..Column::new("codigo", DataType::Text, true)
    };
    execute(&mut db, &mut s, tabela_com_chave("x", texto, vec![])).unwrap();
    inserir(&mut db, &mut s, "x", vec![vec![text("ab")]]).unwrap();
    assert_eq!(
        inserir(&mut db, &mut s, "x", vec![vec![text("ab")]]),
        Err("23505")
    );
    inserir(&mut db, &mut s, "x", vec![vec![text("ac")]]).unwrap();
}

#[test]
fn chave_serial_avanca_e_detecta_duplicata_manual() {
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
        tabela_com_chave("s", serial, vec![col("n", DataType::Text, false)]),
    )
    .unwrap();
    // Sem id: o serial gera 1, 2, ...
    let ins = |nome: &str| Statement::Insert {
        table: TableName::unqualified("s"),
        columns: Some(vec!["n".into()]),
        rows: vec![vec![Expr::Literal(text(nome))]],
        on_conflict: None,
    };
    execute(&mut db, &mut s, ins("a")).unwrap();
    execute(&mut db, &mut s, ins("b")).unwrap();
    // Inserir o id 3 à mão colide com o que o serial vai gerar a seguir.
    inserir(
        &mut db,
        &mut s,
        "s",
        vec![vec![Value::Int4(3), text("manual")]],
    )
    .unwrap();
    assert_eq!(contar(&mut db, &mut s, "s"), 3);
    let err = execute(&mut db, &mut s, ins("c"));
    // O serial gerou 3 e a chave já existe: 23505, como no Postgres.
    assert_eq!(err.unwrap_err().code(), "23505");
}

/// Duas tabelas com as mesmas linhas, uma com chave primária e outra sem: as consultas por
/// igualdade têm de dar o mesmo resultado nas duas.
fn tabelas_com_e_sem_chave() -> (Database, Session) {
    let mut db = Database::new();
    let mut s = Session::new();
    let com = Statement::CreateTable {
        name: TableName::unqualified("com"),
        columns: vec![chave_int4(), col("nome", DataType::Text, false)],
        uniques: Vec::new(),
        fks: Vec::new(),
        if_not_exists: false,
    };
    let sem = Statement::CreateTable {
        name: TableName::unqualified("sem"),
        columns: vec![
            col("id", DataType::Int4, false),
            col("nome", DataType::Text, false),
        ],
        uniques: Vec::new(),
        fks: Vec::new(),
        if_not_exists: false,
    };
    execute(&mut db, &mut s, com).unwrap();
    execute(&mut db, &mut s, sem).unwrap();
    let linhas: Vec<Vec<Value>> = (1..=10)
        .map(|i| vec![Value::Int4(i), text(if i % 2 == 0 { "x" } else { "y" })])
        .collect();
    for nome in ["com", "sem"] {
        inserir(&mut db, &mut s, nome, linhas.clone()).unwrap();
    }
    (db, s)
}

fn filtrar(
    db: &mut Database,
    s: &mut Session,
    tabela: &str,
    filtro: Expr,
) -> Result<Vec<Vec<Value>>, &'static str> {
    let mut select = select_all(TableName::unqualified(tabela));
    select.filter = Some(filtro);
    execute(db, s, Statement::Select(select.into()))
        .map(|r| r.rows)
        .map_err(|e| e.code())
}

fn igual(a: Expr, b: Expr) -> Expr {
    Expr::Compare {
        op: CmpOp::Eq,
        left: Box::new(a),
        right: Box::new(b),
    }
}

fn coluna_id() -> Expr {
    Expr::Column("id".into())
}

fn lit(v: Value) -> Expr {
    Expr::Literal(v)
}

#[test]
fn consulta_por_chave_da_o_mesmo_resultado_que_a_varredura() {
    let casos: Vec<(&str, Expr)> = vec![
        ("id = 5", igual(coluna_id(), lit(Value::Int4(5)))),
        ("5 = id", igual(lit(Value::Int4(5)), coluna_id())),
        (
            "id = 5 AND nome = 'x'",
            Expr::And(
                Box::new(igual(coluna_id(), lit(Value::Int4(5)))),
                Box::new(igual(Expr::Column("nome".into()), lit(text("x")))),
            ),
        ),
        (
            "id = 5 AND nome = 'y' (não casa)",
            Expr::And(
                Box::new(igual(coluna_id(), lit(Value::Int4(5)))),
                Box::new(igual(Expr::Column("nome".into()), lit(text("y")))),
            ),
        ),
        ("id = NULL", igual(coluna_id(), lit(Value::Null))),
        (
            "id = 99999999999 (fora do int4)",
            igual(coluna_id(), lit(Value::Int8(9_999_999_999))),
        ),
        ("id = 1.0", igual(coluna_id(), lit(Value::Float8(1.0)))),
        ("id = 'abc'", igual(coluna_id(), lit(text("abc")))),
    ];
    for (rotulo, filtro) in casos {
        let (mut db, mut s) = tabelas_com_e_sem_chave();
        let com = filtrar(&mut db, &mut s, "com", filtro.clone());
        let sem = filtrar(&mut db, &mut s, "sem", filtro);
        assert_eq!(com, sem, "caso: {rotulo}");
    }
}

#[test]
fn consulta_por_chave_acha_a_linha_e_sem_chave_devolve_vazio() {
    let (mut db, mut s) = tabelas_com_e_sem_chave();
    let achou = filtrar(
        &mut db,
        &mut s,
        "com",
        igual(coluna_id(), lit(Value::Int4(5))),
    )
    .unwrap();
    assert_eq!(achou, vec![vec![Value::Int4(5), text("y")]]);
    let nada = filtrar(
        &mut db,
        &mut s,
        "com",
        igual(coluna_id(), lit(Value::Int4(42))),
    )
    .unwrap();
    assert!(nada.is_empty());
    let nulo = filtrar(&mut db, &mut s, "com", igual(coluna_id(), lit(Value::Null))).unwrap();
    assert!(nulo.is_empty());
}

fn apagar(
    db: &mut Database,
    s: &mut Session,
    nome: &str,
    filtro: Option<Expr>,
) -> Result<String, &'static str> {
    execute(
        db,
        s,
        Statement::Delete {
            table: TableName::unqualified(nome),
            filter: filtro,
        },
    )
    .map(|r| r.command_tag)
    .map_err(|e| e.code())
}

#[test]
fn delete_informa_a_tag_com_o_numero_de_linhas() {
    let (mut db, mut s) = tabelas_com_e_sem_chave();
    let um = igual(coluna_id(), lit(Value::Int4(3)));
    assert_eq!(
        apagar(&mut db, &mut s, "com", Some(um.clone())).unwrap(),
        "DELETE 1"
    );
    assert_eq!(
        apagar(&mut db, &mut s, "com", Some(um)).unwrap(),
        "DELETE 0"
    );
    assert_eq!(apagar(&mut db, &mut s, "sem", None).unwrap(), "DELETE 10");
    assert_eq!(contar(&mut db, &mut s, "sem"), 0);
}

#[test]
fn delete_no_meio_mantem_a_ordem_das_demais() {
    let (mut db, mut s) = tabelas_com_e_sem_chave();
    let pares = Expr::Compare {
        op: CmpOp::Eq,
        left: Box::new(Expr::Column("nome".into())),
        right: Box::new(lit(text("x"))),
    };
    assert_eq!(
        apagar(&mut db, &mut s, "sem", Some(pares)).unwrap(),
        "DELETE 5"
    );
    let restantes = filtrar(&mut db, &mut s, "sem", Expr::Literal(Value::Bool(true))).unwrap();
    let ids: Vec<Value> = restantes.iter().map(|r| r[0].clone()).collect();
    assert_eq!(
        ids,
        vec![1, 3, 5, 7, 9]
            .into_iter()
            .map(Value::Int4)
            .collect::<Vec<_>>()
    );
}

#[test]
fn chave_apagada_pode_ser_reinserida() {
    let (mut db, mut s) = tabelas_com_e_sem_chave();
    apagar(
        &mut db,
        &mut s,
        "com",
        Some(igual(coluna_id(), lit(Value::Int4(4)))),
    )
    .unwrap();
    assert_eq!(
        filtrar(
            &mut db,
            &mut s,
            "com",
            igual(coluna_id(), lit(Value::Int4(4)))
        )
        .unwrap(),
        Vec::<Vec<Value>>::new()
    );
    inserir(
        &mut db,
        &mut s,
        "com",
        vec![vec![Value::Int4(4), text("novo")]],
    )
    .unwrap();
    assert_eq!(
        filtrar(
            &mut db,
            &mut s,
            "com",
            igual(coluna_id(), lit(Value::Int4(4)))
        )
        .unwrap(),
        vec![vec![Value::Int4(4), text("novo")]]
    );
    // E a chave que sobrou continua achando a linha certa, depois da renumeração.
    assert_eq!(
        filtrar(
            &mut db,
            &mut s,
            "com",
            igual(coluna_id(), lit(Value::Int4(10)))
        )
        .unwrap(),
        vec![vec![Value::Int4(10), text("x")]]
    );
}

#[test]
fn delete_com_filtro_invalido_da_erro_estatico() {
    let (mut db, mut s) = tabelas_com_e_sem_chave();
    let nao_booleano = Expr::Column("id".into());
    assert_eq!(
        apagar(&mut db, &mut s, "com", Some(nao_booleano)),
        Err("42804")
    );
    assert_eq!(contar(&mut db, &mut s, "com"), 10);
}

#[test]
fn update_informa_a_tag_com_o_numero_de_linhas() {
    let (mut db, mut s) = tabelas_com_e_sem_chave();
    let mudar = |nome: &str, filtro: Option<Expr>| Statement::Update {
        table: TableName::unqualified(nome),
        assignments: vec![("nome".into(), lit(text("z")))],
        filter: filtro,
        from: None,
    };
    let r = execute(
        &mut db,
        &mut s,
        mudar("com", Some(igual(coluna_id(), lit(Value::Int4(2))))),
    )
    .unwrap();
    assert_eq!(r.command_tag, "UPDATE 1");
    let r = execute(
        &mut db,
        &mut s,
        mudar("com", Some(igual(coluna_id(), lit(Value::Int4(99))))),
    )
    .unwrap();
    assert_eq!(r.command_tag, "UPDATE 0");
    let r = execute(&mut db, &mut s, mudar("sem", None)).unwrap();
    assert_eq!(r.command_tag, "UPDATE 10");
}
