//! Etapa 2: tipos dos parâmetros, `describe` e `bind`.

mod params {
    use mirage_core::{
        CmpOp, Column, DataType, Database, Expr, Select, SelectItem, Session, Statement, TableName,
        Value, bind, describe, execute, prepare,
    };

    fn setup() -> (Database, Session) {
        let mut db = Database::new();
        let mut s = Session::new();
        execute(
            &mut db,
            &mut s,
            Statement::CreateTable {
                name: TableName::unqualified("t"),
                columns: vec![
                    Column::new("id", DataType::Int4, false),
                    Column::new("nome", DataType::Text, false),
                    Column::new("ativo", DataType::Bool, false),
                ],
                uniques: Vec::new(),
                fks: Vec::new(),
                if_not_exists: false,
            },
        )
        .unwrap();
        (db, s)
    }

    fn select(filter: Option<Expr>, projection: Vec<SelectItem>) -> Statement {
        Statement::Select(
            Select {
                from_alias: None,
                from_sub: None,
                joins: Vec::new(),
                group_by: Vec::new(),
                having: None,
                distinct: None,
                from: Some(TableName::unqualified("t")),
                projection,
                filter,
                order_by: vec![],
                limit: None,
                offset: None,
            }
            .into(),
        )
    }

    fn param(n: usize) -> Expr {
        Expr::Param(n)
    }

    #[test]
    fn params_insert_infere_pelas_colunas_alvo() {
        let (db, s) = setup();
        let stmt = Statement::Insert {
            table: TableName::unqualified("t"),
            columns: Some(vec!["id".into(), "nome".into()]),
            rows: vec![vec![param(1), param(2)]],
            on_conflict: None,
        };
        let p = prepare(&db, &s, stmt, &[]).unwrap();
        assert_eq!(p.param_types, vec![DataType::Int4, DataType::Text]);
    }

    #[test]
    fn params_where_com_coluna_bool() {
        let (db, s) = setup();
        let stmt = select(
            Some(Expr::Compare {
                op: CmpOp::Eq,
                left: Box::new(Expr::Column("ativo".into())),
                right: Box::new(param(1)),
            }),
            vec![SelectItem::Wildcard],
        );
        assert_eq!(
            prepare(&db, &s, stmt, &[]).unwrap().param_types,
            vec![DataType::Bool]
        );
    }

    #[test]
    fn params_limit_e_int8() {
        let (db, s) = setup();
        let stmt = Statement::Select(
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
                limit: Some(param(1)),
                offset: None,
            }
            .into(),
        );
        assert_eq!(
            prepare(&db, &s, stmt, &[]).unwrap().param_types,
            vec![DataType::Int8]
        );
    }

    #[test]
    fn params_select_sem_contexto_e_text() {
        let (db, s) = setup();
        let stmt = select(
            None,
            vec![SelectItem::Expr {
                expr: param(1),
                alias: None,
            }],
        );
        assert_eq!(
            prepare(&db, &s, stmt, &[]).unwrap().param_types,
            vec![DataType::Text]
        );
    }

    #[test]
    fn params_tipo_declarado_vence_a_inferencia() {
        let (db, s) = setup();
        let stmt = select(
            Some(Expr::Compare {
                op: CmpOp::Eq,
                left: Box::new(Expr::Column("ativo".into())),
                right: Box::new(param(1)),
            }),
            vec![SelectItem::Wildcard],
        );
        // Declarado como int8 e inferido como bool: conflito, 42P08.
        let err = prepare(&db, &s, stmt.clone(), &[Some(DataType::Int8)]).unwrap_err();
        assert_eq!(err.code(), "42P08");
        // Declarado como text, sem conflito com a inferência: prevalece o declarado.
        let p = prepare(
            &db,
            &s,
            select(
                None,
                vec![SelectItem::Expr {
                    expr: param(1),
                    alias: None,
                }],
            ),
            &[Some(DataType::Int4)],
        )
        .unwrap();
        assert_eq!(p.param_types, vec![DataType::Int4]);
    }

    #[test]
    fn params_tipos_conflitantes_geram_42p08() {
        let (db, s) = setup();
        // $1 comparado com int4 e com text.
        let stmt = select(
            Some(Expr::And(
                Box::new(Expr::Compare {
                    op: CmpOp::Eq,
                    left: Box::new(Expr::Column("id".into())),
                    right: Box::new(param(1)),
                }),
                Box::new(Expr::Compare {
                    op: CmpOp::Eq,
                    left: Box::new(Expr::Column("nome".into())),
                    right: Box::new(param(1)),
                }),
            )),
            vec![SelectItem::Wildcard],
        );
        assert_eq!(prepare(&db, &s, stmt, &[]).unwrap_err().code(), "42P08");
    }

    #[test]
    fn values_texto_invalido_gera_22p02_e_fora_de_faixa_22003() {
        assert_eq!(
            Value::from_text(DataType::Int4, "x").unwrap_err().code(),
            "22P02"
        );
        assert_eq!(
            Value::from_text(DataType::Int4, "9999999999")
                .unwrap_err()
                .code(),
            "22003"
        );
        assert_eq!(
            Value::from_text(DataType::Int4, " 42 ").unwrap(),
            Value::Int4(42)
        );
    }

    #[test]
    fn describe_devolve_colunas_sem_varrer_linhas() {
        let (db, s) = setup();
        let stmt = select(
            None,
            vec![
                SelectItem::Expr {
                    expr: Expr::Column("id".into()),
                    alias: None,
                },
                SelectItem::Expr {
                    expr: Expr::Column("nome".into()),
                    alias: None,
                },
            ],
        );
        let cols = describe(&db, &s, &stmt).unwrap();
        let tipos: Vec<DataType> = cols.iter().map(|c| c.ty).collect();
        assert_eq!(tipos, vec![DataType::Int4, DataType::Text]);
        assert!(
            describe(&db, &s, &Statement::SetSearchPath(vec![]))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn bind_troca_parametros_por_valores() {
        let (mut db, mut s) = setup();
        execute(
            &mut db,
            &mut s,
            Statement::Insert {
                table: TableName::unqualified("t"),
                columns: None,
                rows: vec![vec![
                    Expr::Literal(Value::Int4(1)),
                    Expr::Literal(Value::Text("a".into())),
                    Expr::Literal(Value::Bool(true)),
                ]],
                on_conflict: None,
            },
        )
        .unwrap();
        let stmt = select(
            Some(Expr::Compare {
                op: CmpOp::Eq,
                left: Box::new(Expr::Column("id".into())),
                right: Box::new(param(1)),
            }),
            vec![SelectItem::Wildcard],
        );
        let p = prepare(&db, &s, stmt, &[]).unwrap();
        let bound = bind(&p, vec![Value::Int4(1)]).unwrap();
        let r = execute(&mut db, &mut s, bound).unwrap();
        assert_eq!(r.rows.len(), 1);
    }

    #[test]
    fn id_igual_a_parametro_usa_a_chave_primaria() {
        let mut db = Database::new();
        let mut s = Session::new();
        execute(
            &mut db,
            &mut s,
            Statement::CreateTable {
                name: TableName::unqualified("pk_t"),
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
        let linhas = (1..=3)
            .map(|i| {
                vec![
                    mirage_core::Expr::Literal(Value::Int4(i)),
                    mirage_core::Expr::Literal(Value::Text(format!("n{i}"))),
                ]
            })
            .collect();
        execute(
            &mut db,
            &mut s,
            Statement::Insert {
                table: TableName::unqualified("pk_t"),
                columns: None,
                rows: linhas,
                on_conflict: None,
            },
        )
        .unwrap();
        let stmt = Statement::Select(
            Select {
                from_alias: None,
                from_sub: None,
                joins: Vec::new(),
                group_by: Vec::new(),
                having: None,
                distinct: None,
                from: Some(TableName::unqualified("pk_t")),
                projection: vec![SelectItem::Wildcard],
                filter: Some(Expr::Compare {
                    op: CmpOp::Eq,
                    left: Box::new(Expr::Column("id".into())),
                    right: Box::new(param(1)),
                }),
                order_by: vec![],
                limit: None,
                offset: None,
            }
            .into(),
        );
        let p = prepare(&db, &s, stmt, &[]).unwrap();
        let bound = bind(&p, vec![Value::Int4(2)]).unwrap();
        let r = execute(&mut db, &mut s, bound).unwrap();
        assert_eq!(r.rows, vec![vec![Value::Int4(2), Value::Text("n2".into())]]);
        let bound = bind(&p, vec![Value::Int8(77)]).unwrap();
        let r = execute(&mut db, &mut s, bound).unwrap();
        assert!(r.rows.is_empty());
    }

    #[test]
    fn bind_quantidade_errada_gera_08p01() {
        let (db, s) = setup();
        let stmt = select(
            None,
            vec![SelectItem::Expr {
                expr: param(1),
                alias: None,
            }],
        );
        let p = prepare(&db, &s, stmt, &[]).unwrap();
        assert_eq!(bind(&p, vec![]).unwrap_err().code(), "08P01");
        assert_eq!(
            bind(&p, vec![Value::Null, Value::Null]).unwrap_err().code(),
            "08P01"
        );
    }
}
