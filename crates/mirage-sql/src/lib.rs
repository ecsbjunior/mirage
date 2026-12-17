//! Parsing de SQL (dialeto PostgreSQL) e tradução para o plano do `mirage-core`.

use mirage_core::catalog::{Column, ColumnDefault, TableName};
use mirage_core::error::sqlstate;
use mirage_core::plan::{
    Acao, AggFunc, AlterOp, ArithOp, ConflictAction, Consulta, Distinct, Expr, ForeignKeySpec,
    Join, JoinKind, OnConflict, OrderBy, Select, SelectItem, Statement, UniqueSpec,
};
use mirage_core::{CmpOp, DataType, Database, Error, QueryResult, Result, Session, Value};
use sqlparser::ast::{
    self as ast, BinaryOperator, ColumnOption, GroupByExpr, LimitClause, ObjectNamePart,
    OrderByKind, SelectItem as AstSelectItem, SetExpr, TableFactor, TableObject, UnaryOperator,
};
use sqlparser::dialect::PostgreSqlDialect;
use sqlparser::parser::Parser;

/// Faz parsing de um script SQL, traduz cada comando e executa em ordem.
/// Devolve o resultado de cada comando. Para no primeiro erro.
pub fn execute(db: &mut Database, session: &mut Session, sql: &str) -> Result<Vec<QueryResult>> {
    let mut results = Vec::new();
    for plan in parse(sql)? {
        results.push(mirage_core::execute(db, session, plan)?);
    }
    Ok(results)
}

/// Faz o parsing de um script SQL e devolve os comandos já traduzidos para o plano.
pub fn parse(sql: &str) -> Result<Vec<Statement>> {
    Parser::parse_sql(&PostgreSqlDialect {}, sql)
        .map_err(|e| Error::new(sqlstate::SYNTAX_ERROR, e.to_string()))?
        .into_iter()
        .map(translate)
        .collect()
}

/// Traduz um comando da AST do sqlparser para o plano do core.
pub fn translate(stmt: ast::Statement) -> Result<Statement> {
    use ast::Statement as S;
    match stmt {
        S::CreateSchema {
            schema_name,
            if_not_exists,
            or_replace,
            with,
            options,
            default_collate_spec,
            clone,
        } => {
            if or_replace
                || with.is_some()
                || options.is_some()
                || default_collate_spec.is_some()
                || clone.is_some()
            {
                return unsupported("CREATE SCHEMA com opções");
            }
            let ast::SchemaName::Simple(name) = schema_name else {
                return unsupported("CREATE SCHEMA com AUTHORIZATION");
            };
            Ok(Statement::CreateSchema {
                name: single_name(&name)?,
                if_not_exists,
            })
        }
        S::Drop {
            object_type,
            if_exists,
            names,
            cascade,
            restrict: _,
            purge,
            temporary,
            table,
        } => {
            if purge || temporary || table.is_some() {
                return unsupported("DROP com opções específicas de outro dialeto");
            }
            if object_type == ast::ObjectType::Index {
                let names = names.iter().map(single_name).collect::<Result<Vec<_>>>()?;
                return Ok(Statement::DropIndex { names, if_exists });
            }
            if object_type == ast::ObjectType::Table {
                let names = names.iter().map(table_name).collect::<Result<Vec<_>>>()?;
                return Ok(Statement::DropTable {
                    names,
                    if_exists,
                    cascade,
                });
            }
            if object_type != ast::ObjectType::Schema {
                return unsupported("DROP de objetos que não são schema nem tabela");
            }
            let [name] = names.as_slice() else {
                return unsupported("DROP SCHEMA de vários schemas");
            };
            Ok(Statement::DropSchema {
                name: single_name(name)?,
                if_exists,
                cascade,
            })
        }
        S::AlterTable(ast::AlterTable {
            name,
            if_exists,
            only,
            operations,
            location,
            on_cluster,
            table_type,
            end_token: _,
        }) => {
            if if_exists
                || only
                || location.is_some()
                || on_cluster.is_some()
                || table_type.is_some()
            {
                return unsupported("ALTER TABLE com IF EXISTS, ONLY ou opções de outro dialeto");
            }
            let table = table_name(&name)?;
            let mut ops = Vec::new();
            for operation in operations {
                ops.extend(alter_ops(&operation)?);
            }
            Ok(Statement::AlterTable { table, ops })
        }
        S::Set(ast::Set::SingleAssignment {
            scope: None,
            hivevar: false,
            variable,
            values,
        }) if single_name(&variable)? == "search_path" => {
            let path = values
                .iter()
                .map(|v| match v {
                    ast::Expr::Identifier(id) => Ok(ident_name(id)),
                    ast::Expr::Value(vws) => match &vws.value {
                        ast::Value::SingleQuotedString(s) => Ok(s.clone()),
                        _ => unsupported("valor em SET search_path"),
                    },
                    _ => unsupported("valor em SET search_path"),
                })
                .collect::<Result<Vec<_>>>()?;
            Ok(Statement::SetSearchPath(path))
        }
        // `SET TIME ZONE 'x'` é o mesmo que `SET TimeZone = 'x'`.
        S::Set(ast::Set::SetTimeZone {
            local: false,
            value,
        }) => Ok(Statement::SetGuc {
            name: "TimeZone".to_owned(),
            value: set_value(&value)?,
        }),
        S::Set(ast::Set::SetTimeZone { local: true, .. }) => unsupported("SET LOCAL TIME ZONE"),
        S::Set(ast::Set::SingleAssignment {
            scope: None,
            hivevar: false,
            variable,
            values,
        }) => {
            let [value] = values.as_slice() else {
                return unsupported("SET com mais de um valor");
            };
            Ok(Statement::SetGuc {
                name: single_name(&variable)?,
                value: set_value(value)?,
            })
        }
        S::ShowVariable { variable } => match variable.as_slice() {
            [name] => Ok(Statement::Show(ident_name(name))),
            _ => unsupported("SHOW com nome qualificado"),
        },
        S::CreateTable(ct) => {
            if ct.query.is_some()
                || ct.or_replace
                || ct.temporary
                || ct.like.is_some()
                || ct.clone.is_some()
                || ct.partition_of.is_some()
            {
                return unsupported("CREATE TABLE com constraints ou opções avançadas");
            }
            let mut columns = ct
                .columns
                .iter()
                .map(column_def)
                .collect::<Result<Vec<_>>>()?;
            let mut uniques = Vec::new();
            let mut fks = Vec::new();
            for coluna in &ct.columns {
                uniques.extend(column_uniques(coluna)?);
                fks.extend(column_fks(coluna)?);
            }
            // Uma chave por tabela: conta as de coluna (inline) e as de tabela.
            let table_name = table_name(&ct.name)?;
            let mut chaves = columns.iter().filter(|c| c.primary_key).count();
            chaves += ct
                .constraints
                .iter()
                .filter(|c| matches!(c, ast::TableConstraint::PrimaryKey(_)))
                .count();
            if chaves > 1 {
                return Err(Error::new(
                    sqlstate::INVALID_TABLE_DEFINITION,
                    format!(
                        "multiple primary keys for table \"{}\" are not allowed",
                        table_name.name
                    ),
                ));
            }
            for constraint in &ct.constraints {
                if let ast::TableConstraint::ForeignKey(fk) = constraint {
                    fks.push(fk_spec(
                        fk.name.as_ref().map(ident_name),
                        fk.columns.iter().map(ident_name).collect(),
                        fk,
                    )?);
                    continue;
                }
                let ast::TableConstraint::PrimaryKey(pk) = constraint else {
                    if let ast::TableConstraint::Unique(u) = constraint {
                        uniques.push(unique_spec(u)?);
                        continue;
                    }
                    return unsupported("constraint de tabela (só PRIMARY KEY e UNIQUE)");
                };
                let names = index_columns(&pk.columns)?;
                let [name] = names.as_slice() else {
                    return unsupported("PRIMARY KEY com mais de uma coluna");
                };
                let col = columns
                    .iter_mut()
                    .find(|c| &c.name == name)
                    .ok_or_else(|| {
                        Error::new(
                            sqlstate::UNDEFINED_COLUMN,
                            format!("column \"{name}\" named in key does not exist"),
                        )
                    })?;
                mark_primary_key(col);
            }
            Ok(Statement::CreateTable {
                name: table_name,
                columns,
                uniques,
                fks,
                if_not_exists: ct.if_not_exists,
            })
        }
        S::CreateIndex(ast::CreateIndex {
            name,
            table_name: tabela,
            using,
            columns,
            unique,
            concurrently,
            if_not_exists,
            include,
            nulls_distinct,
            with,
            predicate,
            index_options,
            ..
        }) => {
            let metodo_padrao = matches!(using, None | Some(ast::IndexType::BTree));
            if !metodo_padrao
                || concurrently
                || !include.is_empty()
                || nulls_distinct.is_some()
                || !with.is_empty()
                || !index_options.is_empty()
            {
                return unsupported("CREATE INDEX com método, INCLUDE ou opções avançadas");
            }
            let predicate = predicate.as_ref().map(expr).transpose()?.map(Box::new);
            Ok(Statement::CreateIndex {
                name: name.as_ref().map(single_name).transpose()?,
                table: table_name(&tabela)?,
                columns: index_columns(&columns)?,
                unique,
                if_not_exists,
                predicate,
            })
        }
        S::Update(up) => {
            if up.output.is_some()
                || up.or.is_some()
                || up.on_cluster.is_some()
                || !up.order_by.is_empty()
                || up.limit.is_some()
                || up.settings.is_some()
            {
                return unsupported("UPDATE com RETURNING, LIMIT ou ORDER BY");
            }
            let from = match &up.from {
                None => None,
                Some(ast::UpdateTableFromKind::AfterSet(fontes)) => {
                    let [fonte] = fontes.as_slice() else {
                        return unsupported("UPDATE ... FROM com mais de uma fonte");
                    };
                    if !fonte.joins.is_empty() {
                        return unsupported("UPDATE ... FROM com JOIN");
                    }
                    let (table, alias, sub) = fonte_do_from(&fonte.relation)?;
                    let table = table.unwrap_or_else(|| TableName {
                        schema: None,
                        name: alias.clone().unwrap_or_default(),
                    });
                    Some(Box::new(Join {
                        kind: JoinKind::Inner,
                        table,
                        alias,
                        on: None,
                        sub,
                    }))
                }
                Some(ast::UpdateTableFromKind::BeforeSet(_)) => {
                    return unsupported("UPDATE FROM antes do SET");
                }
            };
            // Com FROM, o RETURNING só enxerga a tabela alvo: a fonte no RETURNING não é suportada.
            if from.is_some() && up.returning.is_some() {
                return unsupported("RETURNING em UPDATE ... FROM");
            }
            let table = single_table(&up.table)?;
            let mut assignments: Vec<(String, Expr)> = Vec::with_capacity(up.assignments.len());
            for a in &up.assignments {
                let ast::AssignmentTarget::ColumnName(name) = &a.target else {
                    return unsupported("SET com lista de colunas entre parênteses");
                };
                let col = single_name(name)?;
                if assignments.iter().any(|(c, _)| c == &col) {
                    return Err(Error::new(
                        sqlstate::SYNTAX_ERROR,
                        format!("multiple assignments to same column \"{col}\""),
                    ));
                }
                assignments.push((col, insert_value(&a.value)?));
            }
            with_returning(
                Statement::Update {
                    table,
                    assignments,
                    filter: up.selection.as_ref().map(expr).transpose()?,
                    from,
                },
                up.returning.as_deref(),
            )
        }
        S::Delete(del) => {
            if !del.tables.is_empty()
                || del.using.is_some()
                || del.output.is_some()
                || del.limit.is_some()
                || !del.order_by.is_empty()
                || del.settings.is_some()
            {
                return unsupported("DELETE com USING, RETURNING, LIMIT ou ORDER BY");
            }
            let tables = match &del.from {
                ast::FromTable::WithFromKeyword(tables) => tables,
                ast::FromTable::WithoutKeyword(_) => {
                    return unsupported("DELETE sem a palavra FROM");
                }
            };
            let [only] = tables.as_slice() else {
                return unsupported("DELETE de mais de uma tabela");
            };
            with_returning(
                Statement::Delete {
                    table: single_table(only)?,
                    filter: del.selection.as_ref().map(expr).transpose()?,
                },
                del.returning.as_deref(),
            )
        }
        S::StartTransaction {
            modes,
            modifier,
            statements,
            ..
        } => {
            if !modes.is_empty() {
                return unsupported("BEGIN com modo de isolamento ou acesso");
            }
            if modifier.is_some() {
                return unsupported("BEGIN DEFERRED, IMMEDIATE ou EXCLUSIVE");
            }
            if !statements.is_empty() {
                return unsupported("BEGIN ... END com comandos dentro");
            }
            Ok(Statement::Begin)
        }
        S::Commit {
            chain, modifier, ..
        } => {
            if chain || modifier.is_some() {
                return unsupported("COMMIT AND CHAIN");
            }
            Ok(Statement::Commit)
        }
        S::Rollback { chain, savepoint } => {
            if chain || savepoint.is_some() {
                return unsupported("ROLLBACK AND CHAIN ou ROLLBACK TO SAVEPOINT");
            }
            Ok(Statement::Rollback)
        }
        S::Insert(ins) => {
            if ins.or.is_some() || ins.replace_into {
                return unsupported("INSERT com OR ou REPLACE INTO");
            }
            let TableObject::TableName(name) = &ins.table else {
                return unsupported("INSERT em função ou subconsulta de tabela");
            };
            let tabela = table_name(name)?;
            let on_conflict = match &ins.on {
                None => None,
                Some(ast::OnInsert::OnConflict(oc)) => Some(on_conflict(oc, &tabela)?),
                Some(_) => return unsupported("INSERT ... ON DUPLICATE KEY UPDATE"),
            };
            let columns = if ins.columns.is_empty() {
                None
            } else {
                Some(
                    ins.columns
                        .iter()
                        .map(single_name)
                        .collect::<Result<Vec<_>>>()?,
                )
            };
            let source = ins
                .source
                .as_ref()
                .ok_or_else(|| unsupported_err("INSERT sem VALUES"))?;
            let SetExpr::Values(values) = source.body.as_ref() else {
                return unsupported("INSERT ... SELECT");
            };
            let rows = values
                .rows
                .iter()
                .map(|row| {
                    row.content
                        .iter()
                        .map(insert_value)
                        .collect::<Result<Vec<_>>>()
                })
                .collect::<Result<Vec<_>>>()?;
            with_returning(
                Statement::Insert {
                    table: tabela,
                    columns,
                    rows,
                    on_conflict,
                },
                ins.returning.as_deref(),
            )
        }
        S::Query(query) => translate_query(*query),
        _ => unsupported("comando SQL"),
    }
}

/// Traduz o SELECT de uma consulta. Antes, normaliza os qualificadores, sem entrar nas
/// subconsultas (IN e FROM): elas têm escopo próprio.
/// A projeção do SELECT chama alguma função de agregação.
fn tem_agregado(s: &ast::Select) -> bool {
    let mut achou = false;
    let _ = sqlparser::ast::visit_expressions(&s.projection, |x: &ast::Expr| {
        if let ast::Expr::Function(f) = x
            && is_aggregate_name(f)
        {
            achou = true;
        }
        std::ops::ControlFlow::<()>::Continue(())
    });
    achou
}

fn traduzir_corpo(s: &mut ast::Select, ordem: &mut Option<ast::OrderBy>) -> Result<Select> {
    let guardadas = esconder_subconsultas(s, ordem);
    normalizar_alias(s, ordem)?;
    restaurar_subconsultas(s, ordem, guardadas);
    translate_select(s.clone())
}

/// Consulta de uma derivada (`FROM (...)`): um SELECT, ou um `UNION ALL` de SELECTs.
fn consulta_de_query(q: ast::Query) -> Result<Consulta> {
    let ast::Query {
        with,
        body,
        order_by,
        limit_clause,
        fetch,
        locks,
        for_clause,
        ..
    } = q;
    if let SetExpr::SetOperation { .. } = *body {
        if with.is_some()
            || order_by.is_some()
            || limit_clause.is_some()
            || fetch.is_some()
            || !locks.is_empty()
            || for_clause.is_some()
        {
            return unsupported("WITH, ORDER BY ou LIMIT em UNION");
        }
        let mut ramos = Vec::new();
        ramos_uniao(*body, &mut ramos)?;
        return Ok(Consulta::UniaoTodos(ramos));
    }
    let q = ast::Query {
        with,
        body,
        order_by,
        limit_clause,
        fetch,
        locks,
        for_clause,
        settings: None,
        format_clause: None,
        pipe_operators: Vec::new(),
    };
    match translate_query(q)? {
        Statement::Select(s) => Ok(Consulta::Select(s)),
        _ => unsupported("subconsulta no FROM"),
    }
}

/// Junta os ramos de um `UNION ALL` aninhado. Qualquer outro operador fica de fora.
fn ramos_uniao(corpo: SetExpr, ramos: &mut Vec<Select>) -> Result<()> {
    match corpo {
        SetExpr::SetOperation {
            op: ast::SetOperator::Union,
            set_quantifier: ast::SetQuantifier::All,
            left,
            right,
        } => {
            ramos_uniao(*left, ramos)?;
            ramos_uniao(*right, ramos)
        }
        SetExpr::Query(q) => match consulta_de_query(*q)? {
            Consulta::Select(s) => {
                ramos.push(*s);
                Ok(())
            }
            Consulta::UniaoTodos(v) => {
                ramos.extend(v);
                Ok(())
            }
        },
        SetExpr::Select(mut s) => {
            ramos.push(traduzir_corpo(&mut s, &mut None)?);
            Ok(())
        }
        _ => unsupported("UNION que não seja UNION ALL"),
    }
}

/// Derivada do FROM ou de um JOIN: a consulta e o alias (`unnamed_subquery`, como no Postgres,
/// quando não há alias).
fn derivada_do_from(f: &TableFactor) -> Result<(Consulta, String)> {
    let TableFactor::Derived {
        lateral: false,
        subquery,
        alias,
        ..
    } = f
    else {
        return unsupported("FROM com LATERAL ou função");
    };
    let nome = match alias {
        Some(a) if a.columns.is_empty() => ident_name(&a.name),
        Some(_) => return unsupported("alias de subconsulta com lista de colunas"),
        // Sem alias, a derivada não tem nome para ser qualificada (como no Postgres).
        None => String::new(),
    };
    Ok((consulta_de_query((**subquery).clone())?, nome))
}

/// `SELECT set_config(nome, valor, local)` sem FROM: altera um GUC da sessão e devolve o valor.
/// Sai como comando próprio, porque a avaliação de expressão não tem acesso à sessão.
fn set_config_de(q: &ast::Query) -> Result<Option<Statement>> {
    let ast::SetExpr::Select(sel) = q.body.as_ref() else {
        return Ok(None);
    };
    let [ast::SelectItem::UnnamedExpr(ast::Expr::Function(f))] = sel.projection.as_slice() else {
        return Ok(None);
    };
    if !sel.from.is_empty() || sel.selection.is_some() {
        return Ok(None);
    }
    if single_name(&f.name).ok().as_deref() != Some("set_config") {
        return Ok(None);
    }
    let ast::FunctionArguments::List(lista) = &f.args else {
        return Ok(None);
    };
    let [nome, valor, local] = lista.args.as_slice() else {
        return unsupported("set_config com número de argumentos diferente de 3");
    };
    let mut lidos = Vec::with_capacity(3);
    for arg in [nome, valor, local] {
        let ast::FunctionArg::Unnamed(ast::FunctionArgExpr::Expr(e)) = arg else {
            return unsupported("set_config com argumento nomeado");
        };
        lidos.push(expr(e)?);
    }
    let [name, value, local] = <[Expr; 3]>::try_from(lidos)
        .map_err(|_| Error::new(sqlstate::UNDEFINED_FUNCTION, "set_config: aridade inválida"))?;
    Ok(Some(Statement::SetConfig { name, value, local }))
}

fn translate_query(mut q: ast::Query) -> Result<Statement> {
    if q.with.is_some() || q.fetch.is_some() || q.for_clause.is_some() {
        return unsupported("WITH, FETCH ou FOR XML/JSON em SELECT");
    }
    if let Some(st) = set_config_de(&q)? {
        return Ok(st);
    }
    // `FOR UPDATE` e `FOR SHARE` simples são aceitos sem travas. O mirage não bloqueia linha:
    // o COMMIT recusa a transação que comitaria por cima de outra alteração (40001). Ver
    // docs/PLANO-FOR-UPDATE.md. Com OF, NOWAIT ou SKIP LOCKED o comportamento muda: recusado.
    if q.locks
        .iter()
        .any(|l| l.of.is_some() || l.nonblock.is_some())
    {
        return unsupported("FOR UPDATE com OF, NOWAIT ou SKIP LOCKED");
    }
    let SetExpr::Select(mut s) = *q.body else {
        return unsupported("SELECT com UNION, VALUES ou subconsulta");
    };
    let select = traduzir_corpo(&mut s, &mut q.order_by)?;
    // Mesmas recusas do PostgreSQL para `FOR UPDATE` em consulta agregada ou com DISTINCT.
    if !q.locks.is_empty() {
        let motivo = if !select.group_by.is_empty() {
            Some("GROUP BY clause")
        } else if select.distinct.is_some() {
            Some("DISTINCT clause")
        } else if select.having.is_some() {
            Some("HAVING clause")
        } else if tem_agregado(&s) {
            Some("aggregate functions")
        } else {
            None
        };
        if let Some(motivo) = motivo {
            return Err(Error::new(
                sqlstate::FEATURE_NOT_SUPPORTED,
                format!("FOR UPDATE is not allowed with {motivo}"),
            ));
        }
    }

    let order_by = match q.order_by {
        None => Vec::new(),
        Some(ob) => match ob.kind {
            OrderByKind::Expressions(items) => items
                .into_iter()
                .map(|item| {
                    if item.options.nulls_first.is_some() {
                        return unsupported("NULLS FIRST / NULLS LAST explícito");
                    }
                    Ok(OrderBy {
                        expr: expr(&item.expr)?,
                        desc: matches!(item.options.sort, Some(ast::OrderBySort::Desc)),
                    })
                })
                .collect::<Result<Vec<_>>>()?,
            OrderByKind::All(_) => return unsupported("ORDER BY ALL"),
        },
    };

    let (limit, offset) = match q.limit_clause {
        None => (None, None),
        Some(LimitClause::LimitOffset {
            limit,
            offset,
            limit_by,
        }) => {
            if !limit_by.is_empty() {
                return unsupported("LIMIT ... BY");
            }
            (
                limit.as_ref().map(expr).transpose()?,
                offset.as_ref().map(|o| expr(&o.value)).transpose()?,
            )
        }
        Some(LimitClause::OffsetCommaLimit { .. }) => {
            return unsupported("LIMIT com vírgula (use LIMIT ... OFFSET ...)");
        }
    };

    Ok(Statement::Select(
        Select {
            order_by,
            limit,
            offset,
            ..select
        }
        .into(),
    ))
}

/// Itens de projeção de SELECT ou de RETURNING.
fn projection_items(items: &[AstSelectItem]) -> Result<Vec<SelectItem>> {
    items
        .iter()
        .map(|item| match item {
            AstSelectItem::UnnamedExpr(e) => Ok(SelectItem::Expr {
                expr: expr(e)?,
                alias: None,
            }),
            AstSelectItem::ExprWithAlias { expr: e, alias } => Ok(SelectItem::Expr {
                expr: expr(e)?,
                alias: Some(ident_name(alias)),
            }),
            AstSelectItem::Wildcard(_) => Ok(SelectItem::Wildcard),
            AstSelectItem::QualifiedWildcard(
                ast::SelectItemQualifiedWildcardKind::ObjectName(nome),
                _,
            ) => match nome.0.as_slice() {
                [ObjectNamePart::Identifier(q)] => Ok(SelectItem::QualifiedWildcard(ident_name(q))),
                _ => unsupported("wildcard com mais de um nível"),
            },
            _ => unsupported("item de projeção não suportado"),
        })
        .collect()
}

/// Envolve um comando de escrita com `RETURNING` quando há itens.
fn with_returning(stmt: Statement, returning: Option<&[AstSelectItem]>) -> Result<Statement> {
    match returning {
        None => Ok(stmt),
        Some(items) => Ok(Statement::Returning {
            stmt: Box::new(stmt),
            items: projection_items(items)?,
        }),
    }
}

/// Com JOIN, `alias.coluna` vira um identificador `alias.coluna` (citado, para não mudar o
/// caso). O executor resolve esse nome depois, com as fontes do FROM (ver `join.rs`).
fn qualificar_com_join(s: &mut ast::Select, ordem: &mut Option<ast::OrderBy>) -> Result<()> {
    let juntar = |e: &mut ast::Expr| {
        if let ast::Expr::CompoundIdentifier(partes) = e
            && partes.len() == 2
        {
            let nome = format!("{}.{}", ident_name(&partes[0]), ident_name(&partes[1]));
            *e = ast::Expr::Identifier(ast::Ident {
                value: nome,
                quote_style: Some('"'),
                span: partes[0].span,
            });
        }
        std::ops::ControlFlow::<()>::Continue(())
    };
    let _ = sqlparser::ast::visit_expressions_mut(s, juntar);
    let _ = sqlparser::ast::visit_expressions_mut(ordem, juntar);
    Ok(())
}

/// Tabela simples do FROM: nome e alias. Sem função, hints ou lista de colunas no alias.
fn tabela_do_from(f: &TableFactor) -> Result<(TableName, Option<String>)> {
    match f {
        TableFactor::Table {
            name,
            alias,
            args: None,
            with_hints,
            ..
        } if with_hints.is_empty() => {
            let alias = match alias {
                None => None,
                Some(a) if a.columns.is_empty() => Some(ident_name(&a.name)),
                Some(_) => return unsupported("alias de tabela com lista de colunas"),
            };
            Ok((table_name(name)?, alias))
        }
        TableFactor::Derived { .. } => unsupported("subconsulta no FROM ainda não suportada"),
        _ => unsupported("FROM com função ou hints"),
    }
}

/// `JOIN ... ON` (INNER ou LEFT) e `CROSS JOIN`. Outros tipos ficam de fora.
fn join_do_ast(j: &ast::Join) -> Result<Join> {
    use ast::JoinOperator as J;
    let on_de = |c: &ast::JoinConstraint| match c {
        ast::JoinConstraint::On(e) => expr(e),
        _ => unsupported("JOIN sem ON (USING, NATURAL ou sem condição)"),
    };
    let (kind, on) = match &j.join_operator {
        J::Join(c) | J::Inner(c) => (JoinKind::Inner, Some(on_de(c)?)),
        J::Left(c) | J::LeftOuter(c) => (JoinKind::Left, Some(on_de(c)?)),
        J::CrossJoin(_) => (JoinKind::Inner, None),
        _ => return unsupported("tipo de JOIN não suportado (só INNER, LEFT e CROSS)"),
    };
    let (table, alias, sub) = fonte_do_from(&j.relation)?;
    let table = table.unwrap_or_else(|| TableName {
        schema: None,
        name: alias.clone().unwrap_or_default(),
    });
    Ok(Join {
        kind,
        table,
        alias,
        on,
        sub,
    })
}

/// Texto de um literal decimal (com ponto, sem expoente), com o sinal se houver.
fn literal_decimal(e: &ast::Expr) -> Option<String> {
    match e {
        ast::Expr::Value(vws) => match &vws.value {
            ast::Value::Number(t, _) if t.contains('.') && !t.contains(['e', 'E']) => {
                Some(t.clone())
            }
            _ => None,
        },
        ast::Expr::UnaryOp {
            op: UnaryOperator::Minus,
            expr: inner,
        } => literal_decimal(inner).map(|t| format!("-{t}")),
        ast::Expr::Nested(inner) => literal_decimal(inner),
        _ => None,
    }
}

/// Arredonda um decimal literal para inteiro, metade para longe de zero, como o `numeric` do
/// PostgreSQL. Só o primeiro dígito depois do ponto importa.
fn arredonda_decimal(texto: &str) -> Option<i64> {
    let (negativo, resto) = match texto.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, texto),
    };
    let (inteiro, frac) = resto.split_once('.')?;
    let inteiro: i64 = inteiro.parse().ok()?;
    let primeira = frac.as_bytes().first().map_or(0, |b| b.wrapping_sub(b'0'));
    let magnitude = inteiro.checked_add(i64::from(primeira >= 5))?;
    Some(if negativo { -magnitude } else { magnitude })
}

/// Tipo de destino de um cast. Só os tipos que o mirage tem.
fn tipo_do_cast(t: &ast::DataType) -> Result<DataType> {
    use ast::TimezoneInfo as Tz;
    Ok(match t {
        ast::DataType::Uuid => DataType::Uuid,
        ast::DataType::BigInt(_) | ast::DataType::Int8(_) => DataType::Int8,
        ast::DataType::Integer(_) | ast::DataType::Int(_) | ast::DataType::Int4(_) => {
            DataType::Int4
        }
        ast::DataType::SmallInt(_) | ast::DataType::Int2(_) => DataType::Int2,
        ast::DataType::Text => DataType::Text,
        ast::DataType::Boolean => DataType::Bool,
        ast::DataType::DoublePrecision | ast::DataType::Float8 => DataType::Float8,
        ast::DataType::JSONB => DataType::Jsonb,
        // `timestamptz` chega como `Tz`, e `timestamp with time zone` como `WithTimeZone`.
        ast::DataType::Timestamp(None, Tz::Tz | Tz::WithTimeZone) => DataType::TimestampTz,
        ast::DataType::Timestamp(None, Tz::None | Tz::WithoutTimeZone) => DataType::Timestamp,
        _ => return unsupported("cast para este tipo"),
    })
}

/// Fonte de um FROM ou de um JOIN: uma tabela (nome e alias), ou uma derivada (consulta e alias).
/// Para derivada, o nome da tabela fica `None`: ela só existe depois de calculada.
#[allow(clippy::type_complexity)]
fn fonte_do_from(
    f: &TableFactor,
) -> Result<(Option<TableName>, Option<String>, Option<Box<Consulta>>)> {
    match f {
        TableFactor::Derived { .. } => {
            let (consulta, alias) = derivada_do_from(f)?;
            Ok((None, Some(alias), Some(Box::new(consulta))))
        }
        outro => {
            let (name, alias) = tabela_do_from(outro)?;
            Ok((Some(name), alias, None))
        }
    }
}

/// Alias de tabela num `FROM` simples (`FROM t AS x`). Sem JOIN, o único qualificador válido é
/// o alias ou o nome da tabela: o alias sai do `FROM` e `x.coluna` vira `coluna`. Outro
/// qualificador continua sem tradução.
/// Corpos de subconsulta guardados durante a normalização de qualificadores: os de IN e os das
/// derivadas do FROM. Cada corpo escondido vira um marcador com o seu número, e a restauração
/// troca cada marcador pelo original certo. Assim a ordem em que o visitor passa pelos nós não
/// importa, inclusive com IN dentro de IN.
fn esconder_subconsultas(s: &mut ast::Select, ordem: &mut Option<ast::OrderBy>) -> Vec<ast::Query> {
    let mut originais: Vec<ast::Query> = Vec::new();
    loop {
        let mut achou = false;
        let mut esconder = |x: &mut ast::Expr| {
            if let ast::Expr::In {
                target: ast::InTarget::Subquery(q),
                ..
            } = x
                && marcador_numero(q).is_none()
            {
                let k = originais.len();
                originais.push(std::mem::replace(&mut **q, marcador(k)));
                achou = true;
            }
            std::ops::ControlFlow::<()>::Continue(())
        };
        let _ = sqlparser::ast::visit_expressions_mut(&mut *s, &mut esconder);
        if let Some(ob) = ordem.as_mut() {
            let _ = sqlparser::ast::visit_expressions_mut(ob, &mut esconder);
        }
        for q in relacoes_derivadas(s) {
            if marcador_numero(q).is_none() {
                let k = originais.len();
                originais.push(std::mem::replace(&mut **q, marcador(k)));
                achou = true;
            }
        }
        if !achou {
            return originais;
        }
    }
}

/// Derivadas do FROM e dos JOINs, na ordem em que aparecem.
fn relacoes_derivadas(s: &mut ast::Select) -> Vec<&mut Box<ast::Query>> {
    let mut out = Vec::new();
    for t in s.from.iter_mut() {
        if let TableFactor::Derived { subquery, .. } = &mut t.relation {
            out.push(subquery);
        }
        for j in t.joins.iter_mut() {
            if let TableFactor::Derived { subquery, .. } = &mut j.relation {
                out.push(subquery);
            }
        }
    }
    out
}

/// Desfaz `esconder_subconsultas`: repete a varredura até não sobrar marcador, porque um original
/// restaurado pode conter outros marcadores (IN dentro de IN).
fn restaurar_subconsultas(
    s: &mut ast::Select,
    ordem: &mut Option<ast::OrderBy>,
    originais: Vec<ast::Query>,
) {
    let mut originais: Vec<Option<ast::Query>> = originais.into_iter().map(Some).collect();
    loop {
        let mut achou = false;
        let mut restaurar = |x: &mut ast::Expr| {
            if let ast::Expr::In {
                target: ast::InTarget::Subquery(q),
                ..
            } = x
                && let Some(k) = marcador_numero(q)
                && let Some(original) = originais.get_mut(k).and_then(Option::take)
            {
                **q = original;
                achou = true;
            }
            std::ops::ControlFlow::<()>::Continue(())
        };
        let _ = sqlparser::ast::visit_expressions_mut(&mut *s, &mut restaurar);
        if let Some(ob) = ordem.as_mut() {
            let _ = sqlparser::ast::visit_expressions_mut(ob, &mut restaurar);
        }
        for q in relacoes_derivadas(s) {
            if let Some(k) = marcador_numero(q)
                && let Some(original) = originais.get_mut(k).and_then(Option::take)
            {
                **q = original;
                achou = true;
            }
        }
        if !achou {
            return;
        }
    }
}

const MARCADOR: &str = "mirage-marcador-";

/// Consulta de marcação, usada no lugar de um corpo guardado: `SELECT 'mirage-marcador-<k>'`.
fn marcador(k: usize) -> ast::Query {
    match Parser::parse_sql(&PostgreSqlDialect {}, &format!("SELECT '{MARCADOR}{k}'")) {
        Ok(mut stmts) => match stmts.pop() {
            Some(ast::Statement::Query(q)) => *q,
            _ => unreachable!("o marcador é uma consulta"),
        },
        Err(_) => unreachable!("o marcador é um SQL válido"),
    }
}

/// Número do marcador, se a consulta for um marcador de `marcador`.
fn marcador_numero(q: &ast::Query) -> Option<usize> {
    let SetExpr::Select(sel) = q.body.as_ref() else {
        return None;
    };
    let [ast::SelectItem::UnnamedExpr(ast::Expr::Value(vws))] = sel.projection.as_slice() else {
        return None;
    };
    let ast::Value::SingleQuotedString(texto) = &vws.value else {
        return None;
    };
    texto.strip_prefix(MARCADOR)?.parse().ok()
}

fn normalizar_alias(s: &mut ast::Select, ordem: &mut Option<ast::OrderBy>) -> Result<()> {
    if s.from.iter().any(|t| !t.joins.is_empty()) {
        return qualificar_com_join(s, ordem);
    }
    let qualificadores: Vec<String> = match s.from.as_slice() {
        [t] if t.joins.is_empty() => match &t.relation {
            TableFactor::Table { name, alias, .. } => {
                // Com alias, o Postgres só aceita o alias como qualificador.
                match alias {
                    Some(a) => {
                        if !a.columns.is_empty() {
                            return unsupported("alias de tabela com lista de colunas");
                        }
                        vec![ident_name(&a.name)]
                    }
                    None => match name.0.last() {
                        Some(ObjectNamePart::Identifier(i)) => vec![ident_name(i)],
                        _ => Vec::new(),
                    },
                }
            }
            _ => Vec::new(),
        },
        _ => Vec::new(),
    };
    // Derivada no FROM sem JOIN: o alias dela é o único qualificador, e continua no plano.
    let qualificadores = match s.from.as_slice() {
        [t] if t.joins.is_empty() => match &t.relation {
            TableFactor::Derived { alias, .. } => match alias {
                Some(a) => vec![ident_name(&a.name)],
                None => Vec::new(),
            },
            _ => qualificadores,
        },
        _ => qualificadores,
    };
    if qualificadores.is_empty() {
        return Ok(());
    }
    if let [t] = s.from.as_mut_slice()
        && let TableFactor::Table { alias, .. } = &mut t.relation
    {
        *alias = None;
    }
    let reescrever = |e: &mut ast::Expr| {
        if let ast::Expr::CompoundIdentifier(partes) = e
            && partes.len() == 2
            && qualificadores.contains(&ident_name(&partes[0]))
        {
            *e = ast::Expr::Identifier(partes[1].clone());
        }
        std::ops::ControlFlow::<()>::Continue(())
    };
    // `alias.*` vira `*`: com uma tabela só, é a mesma coisa.
    for item in s.projection.iter_mut() {
        if let AstSelectItem::QualifiedWildcard(
            ast::SelectItemQualifiedWildcardKind::ObjectName(nome),
            opcoes,
        ) = item
            && let [ObjectNamePart::Identifier(q)] = nome.0.as_slice()
            && qualificadores.contains(&ident_name(q))
        {
            *item = AstSelectItem::Wildcard(opcoes.clone());
        }
    }
    let _ = sqlparser::ast::visit_expressions_mut(s, reescrever);
    let _ = sqlparser::ast::visit_expressions_mut(ordem, reescrever);
    Ok(())
}

fn translate_select(s: ast::Select) -> Result<Select> {
    let GroupByExpr::Expressions(groups, modifiers) = &s.group_by else {
        return unsupported("GROUP BY ALL");
    };
    if !modifiers.is_empty()
        || s.qualify.is_some()
        || s.into.is_some()
        || !s.lateral_views.is_empty()
        || !s.named_window.is_empty()
    {
        return unsupported("GROUP BY com ROLLUP, CUBE ou GROUPING SETS, INTO ou window em SELECT");
    }
    let group_by = groups.iter().map(expr).collect::<Result<Vec<_>>>()?;
    let having = s.having.as_ref().map(expr).transpose()?;
    let distinct = match &s.distinct {
        None | Some(ast::Distinct::All) => None,
        Some(ast::Distinct::Distinct) => Some(Distinct::Todos),
        Some(ast::Distinct::On(exprs)) => Some(Distinct::Em(
            exprs.iter().map(expr).collect::<Result<Vec<_>>>()?,
        )),
    };

    let (from, from_alias, from_sub, joins) = match s.from.as_slice() {
        [] => (None, None, None, Vec::new()),
        [t] => {
            let (name, alias, sub) = fonte_do_from(&t.relation)?;
            let joins = t
                .joins
                .iter()
                .map(join_do_ast)
                .collect::<Result<Vec<_>>>()?;
            (name, alias, sub, joins)
        }
        _ => return unsupported("FROM com mais de uma tabela (JOIN)"),
    };

    let projection = projection_items(&s.projection)?;

    let filter = s.selection.as_ref().map(expr).transpose()?;

    Ok(Select {
        from,
        from_alias,
        from_sub,
        joins,
        group_by,
        having,
        distinct,
        projection,
        filter,
        order_by: Vec::new(),
        limit: None,
        offset: None,
    })
}

fn expr(e: &ast::Expr) -> Result<Expr> {
    use ast::Expr as E;
    Ok(match e {
        E::Identifier(id) => Expr::Column(ident_name(id)),
        E::Value(vws) => match &vws.value {
            ast::Value::Placeholder(p) => Expr::Param(param_index(p)?),
            _ => Expr::Literal(literal(e)?),
        },
        E::Nested(inner) => expr(inner)?,
        E::Case {
            operand,
            conditions,
            else_result,
            ..
        } => {
            let operando = operand.as_deref().map(expr).transpose()?;
            let mut whens = Vec::with_capacity(conditions.len());
            for quando in conditions {
                let condicao = match &operando {
                    // Forma simples: `CASE x WHEN v` vira `x = v`.
                    Some(x) => Expr::Compare {
                        op: CmpOp::Eq,
                        left: Box::new(x.clone()),
                        right: Box::new(expr(&quando.condition)?),
                    },
                    None => expr(&quando.condition)?,
                };
                whens.push((condicao, expr(&quando.result)?));
            }
            let default = else_result
                .as_deref()
                .map(|e| expr(e).map(Box::new))
                .transpose()?;
            Expr::Case { whens, default }
        }
        E::Cast {
            kind: ast::CastKind::Cast | ast::CastKind::DoubleColon,
            expr: inner,
            data_type,
            ..
        } => {
            let ty = tipo_do_cast(data_type)?;
            // Literal decimal é `numeric` no PostgreSQL, que arredonda metade para longe de zero
            // (`2.5::int4` é 3). O mirage guarda o literal como float8, então arredonda aqui.
            if let Some(texto) = literal_decimal(inner)
                && matches!(ty, DataType::Int2 | DataType::Int4 | DataType::Int8)
                && let Some(r) = arredonda_decimal(&texto)
            {
                return Ok(Expr::Cast {
                    expr: Box::new(Expr::Literal(Value::Int8(r))),
                    ty,
                });
            }
            Expr::Cast {
                expr: Box::new(expr(inner)?),
                ty,
            }
        }
        E::In {
            expr: inner,
            target: ast::InTarget::Subquery(subquery),
            negated,
            ..
        } => {
            let Statement::Select(select) = translate_query((**subquery).clone())? else {
                return unsupported("subconsulta de IN");
            };
            Expr::InSubquery {
                expr: Box::new(expr(inner)?),
                select,
                negated: *negated,
            }
        }
        E::CompoundIdentifier(partes) if partes.len() == 2 => Expr::Column(format!(
            "{}.{}",
            ident_name(&partes[0]),
            ident_name(&partes[1])
        )),
        E::Function(f) if is_aggregate_name(f) => aggregate_call(f)?,
        E::Function(f) if is_named(f, "coalesce") => coalesce_call(f)?,
        E::Like {
            negated,
            any,
            expr: value,
            pattern,
            escape_char,
        } => like_expr(value, pattern, *negated, *any, escape_char.is_some(), false)?,
        E::ILike {
            negated,
            any,
            expr: value,
            pattern,
            escape_char,
        } => like_expr(value, pattern, *negated, *any, escape_char.is_some(), true)?,
        E::Function(f) if is_named(f, "date_part") || is_named(f, "date_trunc") => call_expr(f)?,
        // Funções de sistema sem argumentos, como `version()`. A sessão as resolve.
        E::Function(f) => {
            match &f.args {
                ast::FunctionArguments::None => {}
                ast::FunctionArguments::List(list) if list.args.is_empty() => {}
                _ => return unsupported("função com argumentos"),
            }
            Expr::Function(single_name(&f.name)?)
        }
        // Menos unário sobre número literal, por exemplo `-1`.
        E::UnaryOp {
            op: UnaryOperator::Minus,
            expr: inner,
        } => match inner.as_ref() {
            E::Value(vws) => match &vws.value {
                ast::Value::Number(text, _) => Expr::Literal(number_value(&format!("-{text}"))?),
                _ => return unsupported("menos unário sobre algo que não é número"),
            },
            // Sobre expressão, `-e` é `0 - e`, como no PG para tipos numéricos.
            outra => Expr::Arith {
                op: ArithOp::Sub,
                left: Box::new(Expr::Literal(Value::Int4(0))),
                right: Box::new(expr(outra)?),
            },
        },
        E::UnaryOp {
            op: UnaryOperator::Not,
            expr: inner,
        } => Expr::Not(Box::new(expr(inner)?)),
        // `x IN (a, b)` vira `x = a OR x = b`. Com NULL, vale a lógica de três valores.
        E::In {
            expr: target,
            target: ast::InTarget::List(list),
            negated,
            ..
        } => {
            if list.is_empty() {
                return Err(unsupported_err("IN sem valores"));
            }
            Expr::InList {
                expr: Box::new(expr(target)?),
                list: list
                    .iter()
                    .map(expr)
                    .collect::<Result<Vec<_>>>()?
                    .into_boxed_slice(),
                negated: *negated,
            }
        }
        // `x BETWEEN a AND b` é `x >= a AND x <= b`, com NOT quando negado. Com três valores,
        // a lógica de NULL é a mesma do AND, como no Postgres.
        E::Between {
            expr: value,
            negated,
            low,
            high,
        } => {
            let v = expr(value)?;
            let ge = Expr::Compare {
                op: CmpOp::GtEq,
                left: Box::new(v.clone()),
                right: Box::new(expr(low)?),
            };
            let le = Expr::Compare {
                op: CmpOp::LtEq,
                left: Box::new(v),
                right: Box::new(expr(high)?),
            };
            let entre = Expr::And(Box::new(ge), Box::new(le));
            if *negated {
                Expr::Not(Box::new(entre))
            } else {
                entre
            }
        }
        E::IsNull(inner) => Expr::IsNull {
            expr: Box::new(expr(inner)?),
            negated: false,
        },
        E::IsNotNull(inner) => Expr::IsNull {
            expr: Box::new(expr(inner)?),
            negated: true,
        },
        E::BinaryOp { left, op, right } => {
            let (l, r) = (Box::new(expr(left)?), Box::new(expr(right)?));
            let cmp = match op {
                BinaryOperator::And => return Ok(Expr::And(l, r)),
                BinaryOperator::Or => return Ok(Expr::Or(l, r)),
                BinaryOperator::Plus => {
                    return Ok(Expr::Arith {
                        op: ArithOp::Add,
                        left: l,
                        right: r,
                    });
                }
                BinaryOperator::Minus => {
                    return Ok(Expr::Arith {
                        op: ArithOp::Sub,
                        left: l,
                        right: r,
                    });
                }
                BinaryOperator::Eq => CmpOp::Eq,
                BinaryOperator::NotEq => CmpOp::NotEq,
                BinaryOperator::Lt => CmpOp::Lt,
                BinaryOperator::LtEq => CmpOp::LtEq,
                BinaryOperator::Gt => CmpOp::Gt,
                BinaryOperator::GtEq => CmpOp::GtEq,
                _ => return unsupported(&format!("operador {op}")),
            };
            Expr::Compare {
                op: cmp,
                left: l,
                right: r,
            }
        }
        _ => return unsupported("expressão não suportada"),
    })
}

/// Valor de `VALUES` de INSERT. `DEFAULT` sem aspas é a palavra reservada, não um nome.
/// `ON CONFLICT` do INSERT. Sem `WHERE` no alvo, sem `ON CONSTRAINT` e sem `WHERE` no `DO UPDATE`.
fn on_conflict(oc: &ast::OnConflict, tabela: &TableName) -> Result<OnConflict> {
    let target = match &oc.conflict_target {
        None => None,
        Some(ast::ConflictTarget::Columns {
            columns,
            predicate: None,
        }) => Some(columns.iter().map(ident_name).collect()),
        Some(ast::ConflictTarget::Columns {
            predicate: Some(_), ..
        }) => return unsupported("ON CONFLICT com WHERE no alvo (índice parcial)"),
        Some(ast::ConflictTarget::OnConstraint(_)) => {
            return unsupported("ON CONFLICT ON CONSTRAINT");
        }
    };
    let action = match &oc.action {
        ast::OnConflictAction::DoNothing => ConflictAction::DoNothing,
        ast::OnConflictAction::DoUpdate(du) => {
            if du.selection.is_some() {
                return unsupported("ON CONFLICT DO UPDATE com WHERE");
            }
            let mut atribuicoes: Vec<(String, Expr)> = Vec::with_capacity(du.assignments.len());
            for a in &du.assignments {
                let ast::AssignmentTarget::ColumnName(name) = &a.target else {
                    return unsupported("SET com lista de colunas entre parênteses");
                };
                let col = single_name(name)?;
                if atribuicoes.iter().any(|(c, _)| c == &col) {
                    return Err(Error::new(
                        sqlstate::SYNTAX_ERROR,
                        format!("multiple assignments to same column \"{col}\""),
                    ));
                }
                let value = reescrever_conflito(&a.value, tabela)?;
                atribuicoes.push((col, insert_value(&value)?));
            }
            ConflictAction::DoUpdate(atribuicoes)
        }
    };
    Ok(OnConflict { target, action })
}

/// Em `DO UPDATE`, `excluded.c` vira a coluna `excluded.c` (a linha proposta), e `tabela.c` vira
/// `c`, a coluna da linha existente. Outra tabela é recusada.
fn reescrever_conflito(e: &ast::Expr, tabela: &TableName) -> Result<ast::Expr> {
    let mut e = e.clone();
    let mut outra_tabela = false;
    let _ = sqlparser::ast::visit_expressions_mut(&mut e, |x: &mut ast::Expr| {
        if let ast::Expr::CompoundIdentifier(partes) = x
            && partes.len() == 2
        {
            let q = ident_name(&partes[0]);
            if q == "excluded" {
                let c = ident_name(&partes[1]);
                *x = ast::Expr::Identifier(ast::Ident::with_quote('"', format!("excluded.{c}")));
            } else if q == tabela.name {
                *x = ast::Expr::Identifier(partes[1].clone());
            } else {
                outra_tabela = true;
            }
        }
        std::ops::ControlFlow::<()>::Continue(())
    });
    if outra_tabela {
        return unsupported("referência a outra tabela em ON CONFLICT");
    }
    Ok(e)
}

fn insert_value(e: &ast::Expr) -> Result<Expr> {
    match e {
        ast::Expr::Identifier(id)
            if id.quote_style.is_none() && id.value.eq_ignore_ascii_case("default") =>
        {
            Ok(Expr::Default)
        }
        _ => expr(e),
    }
}

/// Literal SQL (número, texto, booleano ou NULL) como `Value`.
fn literal(e: &ast::Expr) -> Result<Value> {
    let ast::Expr::Value(vws) = e else {
        return unsupported("expressão não literal em VALUES");
    };
    Ok(match &vws.value {
        ast::Value::Null => Value::Null,
        ast::Value::Boolean(b) => Value::Bool(*b),
        ast::Value::SingleQuotedString(s) => Value::Text(s.clone()),
        ast::Value::Number(text, _) => number_value(text)?,
        _ => return unsupported("tipo de literal"),
    })
}

/// Número como no Postgres: inteiro que cabe em 32 bits é int4; senão int8; senão float8.
fn number_value(text: &str) -> Result<Value> {
    match text.parse::<i64>() {
        Ok(n) => Ok(match i32::try_from(n) {
            Ok(n) => Value::Int4(n),
            Err(_) => Value::Int8(n),
        }),
        Err(_) => text
            .parse::<f64>()
            .map(Value::Float8)
            .map_err(|_| unsupported_err(&format!("número inválido: {text}"))),
    }
}

/// Índice de um parâmetro `$n`. `?`, `$0` e `$abc` são erro de sintaxe.
fn param_index(p: &str) -> Result<usize> {
    let digits = p.strip_prefix('$').unwrap_or("");
    match digits.parse::<usize>() {
        Ok(n) if n >= 1 && digits.bytes().all(|b| b.is_ascii_digit()) => Ok(n),
        _ => Err(Error::new(
            sqlstate::SYNTAX_ERROR,
            format!("syntax error at or near \"{p}\""),
        )),
    }
}

fn column_def(c: &ast::ColumnDef) -> Result<Column> {
    let (ty, max_len, serial) = column_type(&c.data_type)?;
    let mut col = Column::new(ident_name(&c.name), ty, serial);
    col.max_len = max_len;
    if serial {
        col.serial_next = Some(1);
    }
    for opt in &c.options {
        match &opt.option {
            ColumnOption::NotNull => col.not_null = true,
            ColumnOption::Null if !serial => col.not_null = false,
            ColumnOption::PrimaryKey(_) => mark_primary_key(&mut col),
            // UNIQUE vira constraint à parte, em `column_uniques`.
            ColumnOption::Unique(_) => {}
            // Chave estrangeira de coluna vira constraint à parte, em `column_fks`.
            ColumnOption::ForeignKey(_) => {}
            ColumnOption::Default(e) => {
                if serial {
                    return unsupported("DEFAULT em coluna serial");
                }
                col.default = Some(default_value(e)?);
            }
            _ => {
                return unsupported(
                    "constraint de coluna (NOT NULL, PRIMARY KEY e DEFAULT constante)",
                );
            }
        }
    }
    Ok(col)
}
/// Uma operação de `ALTER TABLE`. `ADD COLUMN` com `UNIQUE` ou `REFERENCES` vira a
/// operação da coluna seguida das constraints.
fn alter_ops(op: &ast::AlterTableOperation) -> Result<Vec<AlterOp>> {
    use ast::AlterTableOperation as O;
    match op {
        O::AddColumn {
            if_not_exists,
            column_def: coluna,
            column_position,
            ..
        } => {
            if column_position.is_some() {
                return unsupported("ADD COLUMN com posição (FIRST ou AFTER)");
            }
            let column = column_def(coluna)?;
            if column.serial_next.is_some() {
                return unsupported("ADD COLUMN de coluna serial");
            }
            let uniques = column_uniques(coluna)?;
            let fks = column_fks(coluna)?;
            if *if_not_exists && (!uniques.is_empty() || !fks.is_empty()) {
                return unsupported("ADD COLUMN IF NOT EXISTS com UNIQUE ou REFERENCES");
            }
            let mut out = vec![AlterOp::AddColumn {
                column,
                if_not_exists: *if_not_exists,
            }];
            out.extend(uniques.into_iter().map(AlterOp::AddUnique));
            out.extend(fks.into_iter().map(AlterOp::AddForeignKey));
            Ok(out)
        }
        O::AddConstraint {
            constraint,
            not_valid,
        } => {
            if *not_valid {
                return unsupported("ADD CONSTRAINT NOT VALID");
            }
            match constraint {
                ast::TableConstraint::Unique(u) => Ok(vec![AlterOp::AddUnique(unique_spec(u)?)]),
                ast::TableConstraint::ForeignKey(fk) => Ok(vec![AlterOp::AddForeignKey(fk_spec(
                    fk.name.as_ref().map(ident_name),
                    fk.columns.iter().map(ident_name).collect(),
                    fk,
                )?)]),
                _ => unsupported("ADD CONSTRAINT que não é UNIQUE nem FOREIGN KEY"),
            }
        }
        O::DropColumn {
            column_names,
            if_exists,
            drop_behavior,
            ..
        } => {
            let [nome] = column_names.as_slice() else {
                return unsupported("DROP COLUMN de mais de uma coluna");
            };
            Ok(vec![AlterOp::DropColumn {
                name: ident_name(nome),
                if_exists: *if_exists,
                cascade: matches!(drop_behavior, Some(ast::DropBehavior::Cascade)),
            }])
        }
        _ => unsupported(
            "ALTER TABLE com operação que não é ADD COLUMN, ADD CONSTRAINT nem DROP COLUMN",
        ),
    }
}

fn mark_primary_key(col: &mut Column) {
    col.primary_key = true;
    col.not_null = true;
}

/// Nomes das colunas de uma chave. Só identificadores simples.
fn index_columns(cols: &[ast::IndexColumn]) -> Result<Vec<String>> {
    cols.iter()
        .map(|c| {
            let opcoes = &c.column.options;
            if matches!(opcoes.sort, Some(ast::OrderBySort::Desc)) || opcoes.nulls_first.is_some() {
                return unsupported("DESC ou NULLS FIRST/LAST em coluna de chave ou índice");
            }
            match &c.column.expr {
                ast::Expr::Identifier(id) => Ok(ident_name(id)),
                _ => unsupported("chave ou índice sobre expressão"),
            }
        })
        .collect()
}

/// Constraints UNIQUE declaradas numa coluna (`c int UNIQUE`).
fn column_uniques(c: &ast::ColumnDef) -> Result<Vec<UniqueSpec>> {
    let mut out = Vec::new();
    for opt in &c.options {
        if let ColumnOption::Unique(u) = &opt.option {
            let mut spec = unique_spec(u)?;
            if spec.columns.is_empty() {
                spec.columns.push(ident_name(&c.name));
            }
            out.push(spec);
        }
    }
    Ok(out)
}

/// UNIQUE de tabela ou de coluna. Só o básico: sem método, INCLUDE, NULLS NOT DISTINCT
/// ou DEFERRABLE.
/// `REFERENCES` na definição da coluna, uma chave por opção.
fn column_fks(c: &ast::ColumnDef) -> Result<Vec<ForeignKeySpec>> {
    let mut out = Vec::new();
    for opt in &c.options {
        if let ColumnOption::ForeignKey(fk) = &opt.option {
            out.push(fk_spec(
                opt.name.as_ref().map(ident_name),
                vec![ident_name(&c.name)],
                fk,
            )?);
        }
    }
    Ok(out)
}

/// Chave estrangeira do SQL para o plano. Sem `MATCH FULL`, `DEFERRABLE` nem `ON UPDATE` que
/// não seja `NO ACTION`; `ON DELETE` aceita `NO ACTION`, `RESTRICT`, `CASCADE` e `SET NULL`.
fn fk_spec(
    nome: Option<String>,
    colunas: Vec<String>,
    fk: &ast::ForeignKeyConstraint,
) -> Result<ForeignKeySpec> {
    if matches!(
        fk.match_kind,
        Some(ast::ConstraintReferenceMatchKind::Full | ast::ConstraintReferenceMatchKind::Partial)
    ) {
        return unsupported("chave estrangeira com MATCH FULL ou PARTIAL");
    }
    if fk.characteristics.as_ref().and_then(|c| c.deferrable) == Some(true) {
        return unsupported("chave estrangeira DEFERRABLE");
    }
    let on_delete = match fk.on_delete {
        None | Some(ast::ReferentialAction::NoAction | ast::ReferentialAction::Restrict) => {
            Acao::SemAcao
        }
        Some(ast::ReferentialAction::Cascade) => Acao::Cascata,
        Some(ast::ReferentialAction::SetNull) => Acao::NulSetado,
        Some(ast::ReferentialAction::SetDefault) => return unsupported("ON DELETE SET DEFAULT"),
    };
    if !matches!(
        fk.on_update,
        None | Some(ast::ReferentialAction::NoAction | ast::ReferentialAction::Restrict)
    ) {
        return unsupported("ON UPDATE diferente de NO ACTION");
    }
    let ref_columns = if fk.referred_columns.is_empty() {
        None
    } else {
        Some(fk.referred_columns.iter().map(ident_name).collect())
    };
    Ok(ForeignKeySpec {
        name: nome,
        columns: colunas,
        ref_table: table_name(&fk.foreign_table)?,
        ref_columns,
        on_delete,
    })
}

fn unique_spec(u: &ast::UniqueConstraint) -> Result<UniqueSpec> {
    if u.index_type.is_some()
        || !u.include.is_empty()
        || !u.index_options.is_empty()
        || u.characteristics.is_some()
        || !matches!(u.nulls_distinct, ast::NullsDistinctOption::None)
    {
        return unsupported("UNIQUE com método, INCLUDE, NULLS ou DEFERRABLE");
    }
    let columns = if u.columns.is_empty() {
        Vec::new()
    } else {
        index_columns(&u.columns)?
    };
    Ok(UniqueSpec {
        name: u.name.as_ref().map(ident_name),
        columns,
    })
}

/// `DEFAULT` só aceita constante: a expressão precisa virar literal.
fn default_value(e: &ast::Expr) -> Result<ColumnDefault> {
    if let ast::Expr::Function(f) = e
        && (is_named(f, "now") || is_named(f, "current_timestamp"))
    {
        return Ok(ColumnDefault::Agora);
    }
    match expr(e)? {
        Expr::Literal(v) => Ok(ColumnDefault::Valor(v)),
        _ => unsupported("DEFAULT com expressão não constante"),
    }
}

/// Tipo do protocolo, limite de `varchar(n)` e se a coluna é `serial`.
fn column_type(t: &ast::DataType) -> Result<(DataType, Option<usize>, bool)> {
    use ast::DataType as T;
    match t {
        T::Varchar(len) | T::CharacterVarying(len) => {
            let max = match len {
                Some(ast::CharacterLength::IntegerLength { length, .. }) => Some(*length as usize),
                _ => None,
            };
            Ok((DataType::Text, max, false))
        }
        T::Custom(name, mods) if mods.is_empty() => {
            match name.to_string().to_lowercase().as_str() {
                "serial" | "serial4" => Ok((DataType::Int4, None, true)),
                "bigserial" | "serial8" => Ok((DataType::Int8, None, true)),
                "timestamptz" => Ok((DataType::TimestampTz, None, false)),
                _ => unsupported(&format!("tipo {t}")),
            }
        }
        _ => Ok((data_type(t)?, None, false)),
    }
}

fn data_type(t: &ast::DataType) -> Result<DataType> {
    use ast::DataType as T;
    Ok(match t {
        T::Int(_) | T::Int4(_) | T::Integer(_) => DataType::Int4,
        T::Int8(_) | T::BigInt(_) => DataType::Int8,
        T::Float8 | T::DoublePrecision => DataType::Float8,
        T::Text => DataType::Text,
        T::Bool | T::Boolean => DataType::Bool,
        T::Uuid => DataType::Uuid,
        T::JSONB => DataType::Jsonb,
        T::SmallInt(_) | T::Int2(_) => DataType::Int2,
        T::Timestamp(precisao, fuso) => {
            if precisao.is_some() {
                return unsupported("timestamp(p): precisão informada");
            }
            match fuso {
                ast::TimezoneInfo::None | ast::TimezoneInfo::WithoutTimeZone => DataType::Timestamp,
                ast::TimezoneInfo::Tz | ast::TimezoneInfo::WithTimeZone => DataType::TimestampTz,
            }
        }
        _ => return unsupported(&format!("tipo {t}")),
    })
}

/// Nome de identificador sem aspas vira minúsculo, como no Postgres.
fn ident_name(id: &ast::Ident) -> String {
    if id.quote_style.is_some() {
        id.value.clone()
    } else {
        id.value.to_lowercase()
    }
}

/// Valor de um `SET <guc> = <valor>` como texto, como o Postgres guarda.
fn set_value(e: &ast::Expr) -> Result<String> {
    match e {
        ast::Expr::Identifier(id) => Ok(ident_name(id)),
        ast::Expr::Value(vws) => match &vws.value {
            ast::Value::SingleQuotedString(s) => Ok(s.clone()),
            ast::Value::Number(n, _) => Ok(n.clone()),
            ast::Value::Boolean(b) => Ok(if *b { "on" } else { "off" }.to_owned()),
            _ => unsupported("valor de SET"),
        },
        _ => unsupported("valor de SET"),
    }
}

fn is_named(f: &ast::Function, nome: &str) -> bool {
    matches!(
        f.name.0.as_slice(),
        [ObjectNamePart::Identifier(id)] if ident_name(id) == nome
    )
}

fn like_expr(
    value: &ast::Expr,
    pattern: &ast::Expr,
    negated: bool,
    any: bool,
    escape: bool,
    insensitive: bool,
) -> Result<Expr> {
    if any || escape {
        return unsupported("LIKE com ESCAPE ou ANY");
    }
    Ok(Expr::Like {
        expr: Box::new(expr(value)?),
        pattern: Box::new(expr(pattern)?),
        negated,
        insensitive,
    })
}

/// `coalesce(a, b, ...)`: só argumentos posicionais, sem DISTINCT, FILTER ou OVER.
/// Chamada de função escalar com argumentos posicionais, como `date_part('hour', col)`.
fn call_expr(f: &ast::Function) -> Result<Expr> {
    use ast::{FunctionArg, FunctionArgExpr, FunctionArguments};
    if f.filter.is_some() || f.over.is_some() {
        return unsupported("FILTER ou OVER em função");
    }
    let FunctionArguments::List(list) = &f.args else {
        return unsupported("função com argumentos");
    };
    if list.duplicate_treatment.is_some() || !list.clauses.is_empty() {
        return unsupported("DISTINCT ou cláusulas em função");
    }
    let args = list
        .args
        .iter()
        .map(|a| match a {
            FunctionArg::Unnamed(FunctionArgExpr::Expr(e)) => expr(e),
            _ => unsupported("argumento nomeado em função"),
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(Expr::Call {
        name: single_name(&f.name)?.into_boxed_str(),
        args: args.into_boxed_slice(),
    })
}

fn coalesce_call(f: &ast::Function) -> Result<Expr> {
    use ast::{FunctionArg, FunctionArgExpr, FunctionArguments};
    if f.filter.is_some() || f.over.is_some() {
        return unsupported("FILTER ou OVER em coalesce");
    }
    let FunctionArguments::List(list) = &f.args else {
        return Err(Error::new(
            sqlstate::SYNTAX_ERROR,
            "coalesce() requires at least one argument",
        ));
    };
    if list.duplicate_treatment.is_some() || !list.clauses.is_empty() {
        return unsupported("DISTINCT ou cláusulas em coalesce");
    }
    if list.args.is_empty() {
        return Err(Error::new(
            sqlstate::SYNTAX_ERROR,
            "coalesce() requires at least one argument",
        ));
    }
    let args = list
        .args
        .iter()
        .map(|a| match a {
            FunctionArg::Unnamed(FunctionArgExpr::Expr(e)) => expr(e),
            _ => unsupported("argumento nomeado ou curinga em coalesce"),
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(Expr::Coalesce(args))
}

fn is_aggregate_name(f: &ast::Function) -> bool {
    matches!(
        f.name.0.as_slice(),
        [ObjectNamePart::Identifier(id)] if matches!(ident_name(id).as_str(), "count" | "max" | "min" | "sum")
    )
}

/// `count(*)`, `count(expr)`, `max(expr)`, `min(expr)` e `sum(expr)`, sem DISTINCT, FILTER ou OVER.
fn aggregate_call(f: &ast::Function) -> Result<Expr> {
    use ast::{DuplicateTreatment, FunctionArg, FunctionArgExpr, FunctionArguments};
    let nome = single_name(&f.name)?;
    let func = match nome.as_str() {
        "count" => AggFunc::Count,
        "max" => AggFunc::Max,
        "min" => AggFunc::Min,
        _ => AggFunc::Sum,
    };
    if f.filter.is_some() || f.over.is_some() || !f.within_group.is_empty() {
        return unsupported("FILTER, OVER ou WITHIN GROUP em agregado");
    }
    let list = match &f.args {
        FunctionArguments::List(list) => list,
        _ => {
            return Err(Error::new(
                sqlstate::SYNTAX_ERROR,
                format!("{nome}() requires an argument"),
            ));
        }
    };
    if matches!(list.duplicate_treatment, Some(DuplicateTreatment::Distinct)) {
        return unsupported("DISTINCT em agregado");
    }
    if !list.clauses.is_empty() {
        return unsupported("cláusulas dentro de agregado");
    }
    let arg = match list.args.as_slice() {
        [FunctionArg::Unnamed(FunctionArgExpr::Wildcard)] if func == AggFunc::Count => None,
        [FunctionArg::Unnamed(FunctionArgExpr::Expr(e))] => Some(Box::new(expr(e)?)),
        [] => {
            return Err(Error::new(
                sqlstate::SYNTAX_ERROR,
                format!("{nome}() requires an argument"),
            ));
        }
        _ => {
            return Err(Error::new(
                sqlstate::SYNTAX_ERROR,
                format!("{nome}(*) is not valid; only count(*) takes *"),
            ));
        }
    };
    Ok(Expr::Aggregate { func, arg })
}

fn single_name(name: &ast::ObjectName) -> Result<String> {
    match name.0.as_slice() {
        [ObjectNamePart::Identifier(id)] => Ok(ident_name(id)),
        _ => unsupported("nome qualificado onde se esperava um nome simples"),
    }
}

/// Tabela simples de um `FROM` ou de um `UPDATE`: sem alias, sem JOIN e sem hints.
fn single_table(t: &ast::TableWithJoins) -> Result<TableName> {
    if !t.joins.is_empty() {
        return unsupported("JOIN em UPDATE ou DELETE");
    }
    match &t.relation {
        ast::TableFactor::Table {
            name,
            alias: None,
            args: None,
            with_hints,
            ..
        } if with_hints.is_empty() => table_name(name),
        _ => unsupported("UPDATE ou DELETE com alias, função ou hints"),
    }
}

fn table_name(name: &ast::ObjectName) -> Result<TableName> {
    match name.0.as_slice() {
        [ObjectNamePart::Identifier(t)] => Ok(TableName::unqualified(ident_name(t))),
        [ObjectNamePart::Identifier(s), ObjectNamePart::Identifier(t)] => {
            Ok(TableName::qualified(ident_name(s), ident_name(t)))
        }
        _ => unsupported("nome de tabela com mais de dois níveis"),
    }
}

fn unsupported_err(what: &str) -> Error {
    Error::new(
        sqlstate::FEATURE_NOT_SUPPORTED,
        format!("feature not supported: {what}"),
    )
}

fn unsupported<T>(what: &str) -> Result<T> {
    Err(unsupported_err(what))
}
