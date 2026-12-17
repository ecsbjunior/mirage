//! Tabelas derivadas: `FROM (SELECT ...) AS x`, `JOIN (SELECT ...) AS x` e `UNION ALL` dentro
//! delas. Antes de executar um comando, cada derivada é calculada e registrada no próprio
//! `Database`, num schema reservado. A consulta de fora então a lê como uma tabela comum: JOIN,
//! IN e as checagens do executor funcionam sem mudança. O registro some ao fim do comando.

use std::borrow::Cow;
use std::collections::BTreeMap;

use crate::catalog::{Column, DERIVED_SCHEMA, Database, Table, TableName};
use crate::error::{Error, Result, sqlstate};
use crate::exec::{projection, run_statement};
use crate::join::resolve_query_with;
use crate::plan::{
    ColumnMeta, Expr, Query, QueryResult, Select, SelectItem, Statement, for_each_expr_mut,
    for_each_root_mut, visit_mut,
};
use crate::session::Session;
use crate::types::{DataType, Value};

/// Tabela de uma fonte: a derivada (pelo nome reservado) ou uma tabela do banco.
pub(crate) fn search<'a>(
    db: &'a Database,
    tables: &'a BTreeMap<String, Table>,
    session: &Session,
    name: &TableName,
) -> Result<Cow<'a, Table>> {
    if name.schema.as_deref() == Some(DERIVED_SCHEMA) {
        return tables
            .get(&name.name)
            .map(Cow::Borrowed)
            .ok_or_else(|| Error::new(sqlstate::UNDEFINED_TABLE, "tabela derivada sumiu"));
    }
    db.table_to_read(name, session.search_path(), session.database())
}

/// Forma do comando para a inferência de parâmetros: as derivadas trocadas por tabelas de nome
/// reservado, com as colunas calculadas e sem linhas. `extras` são as consultas das derivadas,
/// que também têm parâmetros a inferir.
pub(crate) struct Static {
    pub stmt: Statement,
    pub tables: BTreeMap<String, Table>,
    pub extras: Vec<Select>,
}

/// `None` quando o comando não tem derivada.
pub(crate) fn static_value(
    stmt: &Statement,
    db: &Database,
    session: &Session,
) -> Result<Option<Static>> {
    let Statement::Select(s) = stmt else {
        return Ok(None);
    };
    if !has_derived(s) {
        return Ok(None);
    }
    let mut shape = Statement::Select(s.clone());
    let mut tables = BTreeMap::new();
    let mut extras = Vec::new();
    if let Statement::Select(sel) = &mut shape {
        static_select(sel, &mut tables, &mut extras, db, session)?;
    }
    Ok(Some(Static {
        stmt: shape,
        tables,
        extras,
    }))
}

fn static_select(
    s: &mut Select,
    tables: &mut BTreeMap<String, Table>,
    extras: &mut Vec<Select>,
    db: &Database,
    session: &Session,
) -> Result<()> {
    if let Some(c) = s.from_sub.take() {
        s.from = Some(static_query(&c, tables, extras, db, session)?);
    }
    for join in &mut s.joins {
        if let Some(c) = join.sub.take() {
            join.table = static_query(&c, tables, extras, db, session)?;
        }
    }
    let mut error = None;
    for_each_root_mut(s, &mut |top| {
        visit_mut(top, &mut |e| {
            if error.is_none()
                && let Expr::InSubquery { select, .. } = e
                && let Err(err) = static_select(select, tables, extras, db, session)
            {
                error = Some(err);
            }
        });
    });
    error.map_or(Ok(()), Err)
}

fn static_query(
    c: &Query,
    tables: &mut BTreeMap<String, Table>,
    extras: &mut Vec<Select>,
    db: &Database,
    session: &Session,
) -> Result<TableName> {
    let metas = match c {
        Query::Select(s) => {
            let mut s = (**s).clone();
            static_select(&mut s, tables, extras, db, session)?;
            let metas = goals_of(&s, tables, db, session)?;
            extras.push(s);
            metas
        }
        Query::UnionAll(branches) => {
            let mut by_branch = Vec::with_capacity(branches.len());
            for branch in branches {
                let mut s = branch.clone();
                static_select(&mut s, tables, extras, db, session)?;
                by_branch.push((goals_of(&s, tables, db, session)?, unknown_names(&s)));
                extras.push(s);
            }
            let types = ty_union(&by_branch)?;
            by_branch
                .first()
                .map(|(m, _)| m.clone())
                .unwrap_or_default()
                .into_iter()
                .zip(types)
                .map(|(m, ty)| ColumnMeta { name: m.name, ty })
                .collect()
        }
    };
    let columns: Vec<Column> = metas
        .iter()
        .map(|m| Column::new(&m.name, m.ty, false))
        .collect();
    let name = format!("d{}", tables.len() + 1);
    let mut table = Table::derived(columns, Vec::new());
    table.name = name.clone();
    tables.insert(name.clone(), table);
    Ok(TableName {
        schema: Some(DERIVED_SCHEMA.to_owned()),
        name,
    })
}

/// Colunas que a consulta devolve, sem executá-la.
pub(crate) fn goals_of(
    s: &Select,
    tables: &BTreeMap<String, Table>,
    db: &Database,
    session: &Session,
) -> Result<Vec<ColumnMeta>> {
    let search_name = |n: &TableName| search(db, tables, session, n);
    if s.joins.is_empty() {
        let origin = match &s.from {
            Some(n) => Some(search_name(n)?),
            None => None,
        };
        return Ok(projection(s, origin.as_deref())?.0);
    }
    let (resolved, join) = resolve_query_with(s, &search_name, session)?;
    Ok(projection(&resolved, Some(&join.vista))?.0)
}

/// Calcula as derivadas de um comando, em todos os lugares onde elas podem aparecer.
pub(crate) fn materialize_stmt(
    stmt: &mut Statement,
    db: &mut Database,
    session: &mut Session,
) -> Result<()> {
    match stmt {
        Statement::Select(s) => materialize_select(s, db, session),
        Statement::Update { from, .. } => {
            if let Some(origin) = from
                && let Some(c) = origin.sub.take()
            {
                origin.table = materialize_query(&c, db, session)?;
            }
            let mut error = None;
            for_each_expr_mut(stmt, &mut |top| {
                if error.is_none()
                    && let Err(e) = materialize_expr(top, db, session)
                {
                    error = Some(e);
                }
            });
            error.map_or(Ok(()), Err)
        }
        other => {
            let mut error = None;
            for_each_expr_mut(other, &mut |top| {
                if error.is_none()
                    && let Err(e) = materialize_expr(top, db, session)
                {
                    error = Some(e);
                }
            });
            error.map_or(Ok(()), Err)
        }
    }
}

/// Troca as derivadas do SELECT (FROM, JOINs e subconsultas de IN) por tabelas registradas.
pub(crate) fn materialize_select(
    s: &mut Select,
    db: &mut Database,
    session: &mut Session,
) -> Result<()> {
    if let Some(query) = s.from_sub.take() {
        s.from = Some(materialize_query(&query, db, session)?);
    }
    for join in &mut s.joins {
        if let Some(query) = join.sub.take() {
            join.table = materialize_query(&query, db, session)?;
        }
    }
    let mut error = None;
    for_each_root_mut(s, &mut |top| {
        if error.is_none()
            && let Err(e) = materialize_expr(top, db, session)
        {
            error = Some(e);
        }
    });
    error.map_or(Ok(()), Err)
}

/// Subconsultas de IN dentro de uma expressão. O IN em si é avaliado depois, pelo executor;
/// aqui só se materializam as derivadas que ele contém.
fn materialize_expr(e: &mut Expr, db: &mut Database, session: &mut Session) -> Result<()> {
    let mut error = None;
    visit_mut(e, &mut |node| {
        if error.is_none()
            && let Expr::InSubquery { select, .. } = node
            && let Err(err) = materialize_select(select, db, session)
        {
            error = Some(err);
        }
    });
    error.map_or(Ok(()), Err)
}

/// Executa a consulta da derivada, registra o resultado como tabela e devolve o nome dela.
fn materialize_query(query: &Query, db: &mut Database, session: &mut Session) -> Result<TableName> {
    let (columns, rows) = match query {
        Query::Select(s) => {
            let r = execute_select(s, db, session)?;
            (r.columns, r.rows)
        }
        Query::UnionAll(branches) => union_all(branches, db, session)?,
    };
    let columns: Vec<Column> = columns
        .iter()
        .map(|c| Column::new(&c.name, c.ty, false))
        .collect();
    Ok(db.register_derived(Table::derived(columns, rows)))
}

/// `UNION ALL`: concatena os ramos. O tipo de cada coluna sai de todos os ramos (ver
/// `ty_union`), e as linhas são convertidas para ele.
fn union_all(
    branches: &[Select],
    db: &mut Database,
    session: &mut Session,
) -> Result<(Vec<ColumnMeta>, Vec<Vec<Value>>)> {
    let mut results = Vec::with_capacity(branches.len());
    for branch in branches {
        let r = execute_select(branch, db, session)?;
        results.push((r, unknown_names(branch)));
    }
    let metas: Vec<(Vec<ColumnMeta>, Vec<bool>)> = results
        .iter()
        .map(|(r, d)| (r.columns.clone(), d.clone()))
        .collect();
    let types = ty_union(&metas)?;
    let columns = results
        .first()
        .map(|(r, _)| r.columns.clone())
        .unwrap_or_default();
    let mut rows = Vec::new();
    for (r, _) in results {
        for row in r.rows {
            let converted = row
                .into_iter()
                .zip(&types)
                .map(|(v, ty)| v.coerce_to(*ty))
                .collect::<Result<Vec<_>>>()?;
            rows.push(converted);
        }
    }
    let columns = columns
        .into_iter()
        .zip(types)
        .map(|(c, ty)| ColumnMeta { name: c.name, ty })
        .collect();
    Ok((columns, rows))
}

/// Colunas do ramo que são literal desconhecido: `NULL`, texto entre aspas, ou `$n` sem tipo. No
/// PG, um desconhecido assume o tipo da outra coluna do UNION.
fn unknown_names(s: &Select) -> Vec<bool> {
    s.projection
        .iter()
        .map(|item| {
            matches!(
                item,
                SelectItem::Expr {
                    expr: Expr::Literal(Value::Null | Value::Text(_)) | Expr::Param(_),
                    ..
                }
            )
        })
        .collect()
}

/// Tipo de cada coluna do UNION ALL, pelos ramos (colunas, e quais são desconhecidas). Literal
/// desconhecido não conta. Tipos numéricos dão o maior. Tipos diferentes e incompatíveis: `42804`.
pub(crate) fn ty_union(branches: &[(Vec<ColumnMeta>, Vec<bool>)]) -> Result<Vec<DataType>> {
    let n = branches.first().map_or(0, |(c, _)| c.len());
    if branches.iter().any(|(c, _)| c.len() != n) {
        return Err(Error::new(
            sqlstate::SYNTAX_ERROR,
            "each UNION query must have the same number of columns",
        ));
    }
    let mut types = Vec::with_capacity(n);
    for i in 0..n {
        let mut ty: Option<DataType> = None;
        for (columns, desc) in branches {
            if desc.get(i).copied().unwrap_or(false) {
                continue;
            }
            let t = columns[i].ty;
            ty = Some(match ty {
                None => t,
                Some(a) => combine(a, t)?,
            });
        }
        types.push(ty.unwrap_or(DataType::Text));
    }
    Ok(types)
}

fn combine(a: DataType, b: DataType) -> Result<DataType> {
    fn rank(t: DataType) -> Option<u8> {
        match t {
            DataType::Int2 => Some(0),
            DataType::Int4 => Some(1),
            DataType::Int8 => Some(2),
            DataType::Float8 => Some(3),
            _ => None,
        }
    }
    if a == b {
        return Ok(a);
    }
    if let (Some(x), Some(y)) = (rank(a), rank(b)) {
        return Ok(if x >= y { a } else { b });
    }
    if matches!(
        (a, b),
        (DataType::Timestamp, DataType::TimestampTz) | (DataType::TimestampTz, DataType::Timestamp)
    ) {
        return Ok(DataType::TimestampTz);
    }
    Err(Error::new(
        sqlstate::DATATYPE_MISMATCH,
        format!(
            "UNION types {} and {} cannot be matched",
            a.name(),
            b.name()
        ),
    ))
}

/// Executa um SELECT (com as derivadas dele materializadas) e devolve o resultado.
fn execute_select(s: &Select, db: &mut Database, session: &mut Session) -> Result<QueryResult> {
    let mut s = s.clone();
    materialize_select(&mut s, db, session)?;
    run_statement(db, session, Statement::Select(Box::new(s)))
}

fn has_derived(s: &Select) -> bool {
    if s.from_sub.is_some() || s.joins.iter().any(|j| j.sub.is_some()) {
        return true;
    }
    let mut copy = s.clone();
    let mut found_any = false;
    for_each_root_mut(&mut copy, &mut |top| {
        visit_mut(top, &mut |e| {
            if let Expr::InSubquery { select, .. } = e
                && has_derived(select)
            {
                found_any = true;
            }
        });
    });
    found_any
}
