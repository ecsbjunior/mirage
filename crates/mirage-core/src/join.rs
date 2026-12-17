//! JOIN no SELECT: resolução de nomes e junção das linhas. Ver docs/PLANO-JOIN.md.
//!
//! A consulta é resolvida antes de qualquer uso: colunas viram `alias.coluna` e `*` vira a
//! lista explícita de colunas. Depois disso, o resto do executor só enxerga nomes canônicos,
//! numa tabela virtual (`Juncao::vista`) cujas colunas são as das fontes em ordem.

use std::borrow::Cow;

use crate::catalog::{Column, Database, Table, TableName};
use crate::error::{Error, Result, sqlstate};
use crate::exec::{eval, passes};
use crate::plan::{Distinct, Expr, JoinKind, Select, SelectItem, Statement, visit_mut};
use crate::session::Session;
use crate::types::Value;

/// Uma fonte do FROM (tabela base ou juntada).
pub(crate) struct Source {
    pub alias: String,
    /// Posição da primeira coluna desta fonte na tabela virtual.
    pub offset: usize,
    pub width: usize,
    pub columns: Vec<String>,
}

/// Resultado da resolução: as fontes e a tabela virtual com colunas `alias.coluna`.
pub(crate) struct JoinView {
    pub vista: Table,
    pub sources: Vec<Source>,
}

/// Resolve uma consulta com JOIN. Devolve a consulta com nomes canônicos e a tabela virtual.
/// Chamar só com `select.joins` não vazio. Idempotente: resolver de novo dá o mesmo resultado.
pub(crate) fn resolve_query(
    select: &Select,
    db: &Database,
    session: &Session,
) -> Result<(Select, JoinView)> {
    resolve_query_with(
        select,
        &|n| db.table_to_read(n, session.search_path(), session.database()),
        session,
    )
}

/// Igual a `resolve_query`, com as tabelas vindas da busca. O inferidor de parâmetros usa
/// isso para enxergar as tabelas derivadas antes de elas serem calculadas.
pub(crate) fn resolve_query_with<'a>(
    select: &Select,
    search: &dyn Fn(&TableName) -> Result<Cow<'a, Table>>,
    _session: &Session,
) -> Result<(Select, JoinView)> {
    let base = select
        .from
        .clone()
        .ok_or_else(|| Error::new(sqlstate::SYNTAX_ERROR, "JOIN sem tabela no FROM"))?;

    let mut inputs: Vec<(TableName, Option<String>)> = vec![(base, select.from_alias.clone())];
    inputs.extend(
        select
            .joins
            .iter()
            .map(|j| (j.table.clone(), j.alias.clone())),
    );

    let mut sources: Vec<Source> = Vec::new();
    let mut columns_view: Vec<Column> = Vec::new();
    for (name, alias) in inputs {
        let t = search(&name)?;
        let alias = alias.unwrap_or_else(|| name.name.clone());
        if sources.iter().any(|f| f.alias == alias) {
            return Err(Error::new(
                sqlstate::DUPLICATE_ALIAS,
                format!("table name \"{alias}\" specified more than once"),
            ));
        }
        let offset = columns_view.len();
        for c in &t.columns {
            columns_view.push(Column {
                name: format!("{alias}.{}", c.name),
                ..c.clone()
            });
        }
        sources.push(Source {
            alias,
            offset,
            width: t.columns.len(),
            columns: t.columns.iter().map(|c| c.name.clone()).collect(),
        });
    }

    let mut s = select.clone();
    let total = sources.len();

    // `*` e `alias.*` viram a lista explícita de colunas de cada fonte.
    let mut projection = Vec::with_capacity(s.projection.len());
    for item in std::mem::take(&mut s.projection) {
        match item {
            SelectItem::Wildcard => {
                for f in &sources {
                    projection.extend(source_columns(f));
                }
            }
            SelectItem::QualifiedWildcard(alias) => {
                let f = source_by_alias(&sources, &alias)?;
                projection.extend(source_columns(f));
            }
            SelectItem::Expr { mut expr, alias } => {
                rewrite(&mut expr, &sources[..total])?;
                projection.push(SelectItem::Expr { expr, alias });
            }
        }
    }
    s.projection = projection;

    if let Some(f) = &mut s.filter {
        rewrite(f, &sources[..total])?;
    }
    // ORDER BY com nome sem qualificador: o nome de saída tem precedência sobre a coluna de
    // entrada, como no Postgres. Ex.: `SELECT pm.* ... ORDER BY name` com `name` em duas tabelas.
    for o in &mut s.order_by {
        if let Expr::Column(name) = &o.expr
            && !name.contains('.')
            && let Some(output) = output_expr(&s.projection, name)?
        {
            o.expr = output;
            continue;
        }
        rewrite(&mut o.expr, &sources[..total])?;
    }
    // Cada `ON` só enxerga as fontes até a própria junção, como no Postgres.
    for (j, join) in s.joins.iter_mut().enumerate() {
        if let Some(on) = &mut join.on {
            rewrite(on, &sources[..j + 2])?;
        }
    }
    for g in &mut s.group_by {
        rewrite(g, &sources[..total])?;
    }
    if let Some(h) = &mut s.having {
        rewrite(h, &sources[..total])?;
    }
    if let Some(Distinct::DistinctOn(exprs)) = &mut s.distinct {
        for e in exprs {
            rewrite(e, &sources[..total])?;
        }
    }

    let vista = Table::vista(columns_view);
    Ok((s, JoinView { vista, sources }))
}

/// Forma resolvida de um statement. Só SELECT com JOIN muda.
pub(crate) fn resolver_stmt(
    stmt: Statement,
    db: &Database,
    session: &Session,
) -> Result<Statement> {
    match stmt {
        Statement::Select(s) if !s.joins.is_empty() => Ok(Statement::Select(Box::new(
            resolve_query(&s, db, session)?.0,
        ))),
        other => Ok(other),
    }
}

/// Junta as linhas das fontes na ordem do FROM. Laço aninhado: O(n × m) por JOIN.
/// Separa o WHERE (já resolvido) em predicados empurrados para cada fonte e no resto. Um
/// conjunto `AND` só cita uma fonte, e ela aceita o empurrão: a base, ou a juntada por INNER
/// (numa LEFT, o lado nulável não pode ser filtrado antes do join). `pre[i]` é o filtro da
/// fonte `i`; o resto fica no WHERE, avaliado depois do join.
pub(crate) fn push_down_filter(
    select: &Select,
    join: &JoinView,
) -> (Vec<Option<Expr>>, Option<Expr>) {
    let mut pre: Vec<Option<Expr>> = vec![None; join.sources.len()];
    let mut rest: Vec<Expr> = Vec::new();
    let mut sets = Vec::new();
    if let Some(f) = &select.filter {
        split_and(f, &mut sets);
    }
    for c in sets {
        let idxs: Vec<Option<usize>> = columns_of(&c)
            .iter()
            .map(|name| {
                let alias = name.split_once('.').map_or(name.as_str(), |(a, _)| a);
                join.sources.iter().position(|f| f.alias == alias)
            })
            .collect();
        let unique_only = match idxs.as_slice() {
            [Some(i), rest @ ..] if rest.iter().all(|x| *x == Some(*i)) => Some(*i),
            _ => None,
        };
        // Sem coluna, o conjunto é constante: fica no WHERE.
        let accepts = |i: usize| i == 0 || select.joins[i - 1].kind == JoinKind::Inner;
        match unique_only {
            Some(i) if accepts(i) => {
                pre[i] = Some(match pre[i].take() {
                    None => c,
                    Some(before) => Expr::And(Box::new(before), Box::new(c)),
                });
            }
            _ => rest.push(c),
        }
    }
    let rest = rest
        .into_iter()
        .reduce(|a, b| Expr::And(Box::new(a), Box::new(b)));
    (pre, rest)
}

fn split_and(e: &Expr, output: &mut Vec<Expr>) {
    match e {
        Expr::And(a, b) => {
            split_and(a, output);
            split_and(b, output);
        }
        other => output.push(other.clone()),
    }
}

/// Nomes de coluna citados pela expressão.
fn columns_of(e: &Expr) -> Vec<String> {
    let acc = std::cell::RefCell::new(Vec::new());
    crate::exec::any_node(e, &|n| {
        if let Expr::Column(c) = n {
            acc.borrow_mut().push(c.clone());
        }
        false
    });
    acc.into_inner()
}

/// Linhas de uma fonte que passam pelo filtro empurrado. Sem filtro, devolve as linhas.
fn filter_source(
    rows: &[Vec<Value>],
    f: &Source,
    pred: Option<&Expr>,
    cols: &[Column],
) -> Result<Vec<Vec<Value>>> {
    let Some(p) = pred else {
        return Ok(rows.to_vec());
    };
    let until = f.offset + f.width;
    let mut output = Vec::new();
    for r in rows {
        // A expressão usa posições da tabela virtual: a linha da fonte vai no seu offset.
        let mut virtual_row = vec![Value::Null; until];
        for (dst, v) in virtual_row[f.offset..].iter_mut().zip(r) {
            *dst = v.clone();
        }
        if passes(&eval(p, &virtual_row, &cols[..until])?) {
            output.push(r.clone());
        }
    }
    Ok(output)
}

pub(crate) fn joined_rows(
    select: &Select,
    join: &JoinView,
    db: &Database,
    session: &Session,
    pre: &[Option<Expr>],
) -> Result<Vec<Vec<Value>>> {
    let base = select
        .from
        .as_ref()
        .ok_or_else(|| Error::new(sqlstate::SYNTAX_ERROR, "JOIN sem tabela no FROM"))?;
    let t0 = db.table_to_read(base, session.search_path(), session.database())?;
    let cols_vista = join.vista.columns.as_slice();
    let mut rows: Vec<Vec<Value>> =
        filter_source(t0.rows(), &join.sources[0], pre[0].as_ref(), cols_vista)?;

    for (j, joined_ast) in select.joins.iter().enumerate() {
        let t = db.table_to_read(&joined_ast.table, session.search_path(), session.database())?;
        let f = &join.sources[j + 1];
        let until = f.offset + f.width;
        let cols = &join.vista.columns[..until];
        let right_side = filter_source(t.rows(), f, pre[j + 1].as_ref(), cols)?;
        let mut new_rows: Vec<Vec<Value>> = Vec::new();
        for lhs in &rows {
            let mut matched = false;
            for dir in &right_side {
                let mut joined = Vec::with_capacity(until);
                joined.extend_from_slice(lhs);
                joined.extend_from_slice(dir);
                let ok = match &joined_ast.on {
                    None => true,
                    Some(on) => passes(&eval(on, &joined, cols)?),
                };
                if ok {
                    matched = true;
                    new_rows.push(joined);
                }
            }
            if !matched && joined_ast.kind == JoinKind::Left {
                let mut joined = lhs.clone();
                joined.extend(std::iter::repeat_n(Value::Null, f.width));
                new_rows.push(joined);
            }
        }
        rows = new_rows;
    }
    Ok(rows)
}

/// Expressão do item de projeção cujo nome de saída é `nome`. Igual em todos os itens que casam;
/// itens diferentes com o mesmo nome dão `42702`, como no Postgres.
fn output_expr(projection: &[SelectItem], name: &str) -> Result<Option<Expr>> {
    let mut found_rows: Vec<&Expr> = Vec::new();
    for item in projection {
        if let SelectItem::Expr { expr, alias } = item {
            let output_name = match (alias, expr) {
                (Some(a), _) => a.as_str(),
                (None, Expr::Column(c)) => c.rsplit('.').next().unwrap_or(c),
                _ => continue,
            };
            if output_name == name {
                found_rows.push(expr);
            }
        }
    }
    match found_rows.split_first() {
        None => Ok(None),
        Some((first, rest)) => {
            if rest.iter().any(|e| e != first) {
                return Err(Error::new(
                    sqlstate::AMBIGUOUS_COLUMN,
                    format!("ORDER BY \"{name}\" is ambiguous"),
                ));
            }
            Ok(Some((*first).clone()))
        }
    }
}

fn source_columns(f: &Source) -> Vec<SelectItem> {
    f.columns
        .iter()
        .map(|c| SelectItem::Expr {
            expr: Expr::Column(format!("{}.{c}", f.alias)),
            alias: None,
        })
        .collect()
}

fn source_by_alias<'a>(sources: &'a [Source], alias: &str) -> Result<&'a Source> {
    sources.iter().find(|f| f.alias == alias).ok_or_else(|| {
        Error::new(
            sqlstate::UNDEFINED_TABLE,
            format!("missing FROM-clause entry for table \"{alias}\""),
        )
    })
}

/// Reescreve as colunas de uma expressão para a forma `alias.coluna`.
fn rewrite(e: &mut Expr, sources: &[Source]) -> Result<()> {
    let mut error = None;
    visit_mut(e, &mut |node| {
        if error.is_some() {
            return;
        }
        if let Expr::Column(name) = node {
            match resolve_name(name, sources) {
                Ok(new_item) => *name = new_item,
                Err(err) => error = Some(err),
            }
        }
    });
    error.map_or(Ok(()), Err)
}

fn resolve_name(name: &str, sources: &[Source]) -> Result<String> {
    if let Some((alias, column)) = name.split_once('.') {
        let f = source_by_alias(sources, alias)?;
        if !f.columns.iter().any(|c| c == column) {
            return Err(Error::new(
                sqlstate::UNDEFINED_COLUMN,
                format!("column \"{name}\" does not exist"),
            ));
        }
        return Ok(name.to_owned());
    }
    let found_rows: Vec<&Source> = sources
        .iter()
        .filter(|f| f.columns.iter().any(|c| c == name))
        .collect();
    match found_rows.as_slice() {
        [] => Err(Error::new(
            sqlstate::UNDEFINED_COLUMN,
            format!("column \"{name}\" does not exist"),
        )),
        [f] => Ok(format!("{}.{name}", f.alias)),
        _ => Err(Error::new(
            sqlstate::AMBIGUOUS_COLUMN,
            format!("column reference \"{name}\" is ambiguous"),
        )),
    }
}
