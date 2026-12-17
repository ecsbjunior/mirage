//! GROUP BY, HAVING, DISTINCT e DISTINCT ON.
//!
//! Numa consulta agrupada (ou agregada), cada expressão é avaliada por grupo: uma subexpressão
//! igual a uma chave de GROUP BY vira o valor da chave, e um agregado vira o valor calculado
//! sobre as linhas do grupo. Uma coluna solta fora dessas duas formas é erro `42803`. Essa
//! checagem é estática, então vale também quando não há nenhuma linha.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use crate::catalog::{Column, Table};
use crate::error::{Error, Result, sqlstate};
use crate::exec::{aggregate, any_node, compare_keys, constant_count, eval, passes};
use crate::index::IndexKey;
use crate::plan::{ColumnMeta, Distinct, Expr, OrderBy, QueryResult, Select};
use crate::types::Value;

/// Um grupo: os valores das chaves de GROUP BY e as linhas que pertencem a ele.
pub(crate) struct Group<'a> {
    key: Vec<Value>,
    rows: Vec<&'a Vec<Value>>,
}

/// Uma linha de saída antes do corte: a projeção, as chaves de ORDER BY e as de DISTINCT ON.
type Item = (Vec<Value>, Vec<Value>, Vec<Value>);

/// Consulta sem GROUP BY mas com agregado ou HAVING: uma linha de saída, sobre todas as linhas
/// filtradas.
pub(crate) fn finish_grouped(
    select: &Select,
    table: Option<&Table>,
    metas: Vec<ColumnMeta>,
    exprs: Vec<Expr>,
    cols: &[Column],
    rows: Vec<&Vec<Value>>,
) -> Result<QueryResult> {
    check_distinct(select, &exprs)?;
    let dep = dependents(select, table);
    check_all(select, &exprs, &dep)?;

    let groups = group(select, rows, cols)?;
    let ctx = Ctx {
        select,
        dep: &dep,
        cols,
    };
    let groups = match &select.having {
        None => groups,
        Some(h) => {
            check_grouping(h, &select.group_by, &dep)?;
            let mut kept = Vec::new();
            for g in groups {
                if passes(&ctx.evaluate(h, &g)?) {
                    kept.push(g);
                }
            }
            kept
        }
    };
    finalize(select, metas, &exprs, groups, |e, g| ctx.evaluate(e, g))
}

/// Contexto fixo de uma consulta agrupada.
struct Ctx<'a> {
    select: &'a Select,
    /// Colunas que dependem da chave primária agrupada (valem o valor da primeira linha).
    dep: &'a [String],
    cols: &'a [Column],
}

impl Ctx<'_> {
    fn evaluate(&self, e: &Expr, group: &Group) -> Result<Value> {
        let swapped = replace_with(e, self, group)?;
        eval(&swapped, &[], &[])
    }
}

/// Com GROUP BY da chave primária de uma tabela, o Postgres aceita as outras colunas dela, pois
/// cada grupo tem uma linha só. Só vale para tabela única (a vista de JOIN não tem chave).
fn dependents(select: &Select, table: Option<&Table>) -> Vec<String> {
    let Some(t) = table else { return Vec::new() };
    let Some(pk) = t.pk_column() else {
        return Vec::new();
    };
    let name_pk = &t.columns[pk].name;
    let group_by_pk = select
        .group_by
        .iter()
        .any(|g| matches!(g, Expr::Column(c) if c == name_pk));
    if group_by_pk {
        t.columns.iter().map(|c| c.name.clone()).collect()
    } else {
        Vec::new()
    }
}

/// Consulta sem agregação, com DISTINCT ou DISTINCT ON. Cada linha vira um contexto.
pub(crate) fn finish_rows(
    select: &Select,
    metas: Vec<ColumnMeta>,
    exprs: Vec<Expr>,
    cols: &[Column],
    rows: Vec<&Vec<Value>>,
) -> Result<QueryResult> {
    check_distinct(select, &exprs)?;
    finalize(select, metas, &exprs, rows, |e, row| eval(e, row, cols))
}

/// Forma as linhas em grupos pelas chaves de GROUP BY, na ordem da primeira ocorrência. Sem
/// GROUP BY há um grupo só, que existe mesmo sem linhas (é o que faz `count(*)` dar 0).
fn group<'a>(
    select: &Select,
    rows: Vec<&'a Vec<Value>>,
    cols: &[Column],
) -> Result<Vec<Group<'a>>> {
    if select.group_by.is_empty() {
        return Ok(vec![Group {
            key: Vec::new(),
            rows,
        }]);
    }
    // NULL é um grupo como qualquer outro valor: `IndexKey::stored` dá `None` só para NULL.
    let mut index: HashMap<Vec<Option<IndexKey>>, usize> = HashMap::new();
    let mut groups: Vec<Group<'a>> = Vec::new();
    for row in rows {
        let key = select
            .group_by
            .iter()
            .map(|g| eval(g, row, cols))
            .collect::<Result<Vec<Value>>>()?;
        let id = key_of(&key);
        match index.get(&id) {
            Some(&i) => groups[i].rows.push(row),
            None => {
                index.insert(id, groups.len());
                groups.push(Group {
                    key,
                    rows: vec![row],
                });
            }
        }
    }
    Ok(groups)
}

/// Avalia uma expressão para um grupo: troca as chaves e os agregados por valores e calcula.
fn replace_with(e: &Expr, ctx: &Ctx, group: &Group) -> Result<Expr> {
    let keys = &ctx.select.group_by;
    if let Some(i) = keys.iter().position(|k| k == e) {
        return Ok(Expr::Literal(group.key[i].clone()));
    }
    let r = |x: &Expr| replace_with(x, ctx, group);
    Ok(match e {
        Expr::Cast { expr, ty } => Expr::Cast {
            expr: Box::new(r(expr)?),
            ty: *ty,
        },
        Expr::Aggregate { func, arg } => {
            Expr::Literal(aggregate(*func, arg.as_deref(), &group.rows, ctx.cols)?)
        }
        Expr::Column(c) if ctx.dep.contains(c) => {
            // Dependente da chave: a linha do grupo é uma só, então vale a primeira.
            let i = ctx.cols.iter().position(|col| col.name == *c);
            let value = match (i, group.rows.first()) {
                (Some(i), Some(row)) => row[i].clone(),
                _ => Value::Null,
            };
            Expr::Literal(value)
        }
        Expr::InSubquery { .. } => {
            return Err(Error::new(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "feature not supported: IN (SELECT ...) em consulta agrupada",
            ));
        }
        Expr::InList {
            expr,
            list,
            negated,
        } => Expr::InList {
            expr: Box::new(r(expr)?),
            list: list
                .iter()
                .map(&r)
                .collect::<Result<Vec<_>>>()?
                .into_boxed_slice(),
            negated: *negated,
        },
        Expr::Column(c) => return Err(column_outside_group(c)),
        Expr::Literal(_) | Expr::Param(_) | Expr::Default | Expr::Function(_) => e.clone(),
        Expr::Not(x) => Expr::Not(Box::new(r(x)?)),
        Expr::And(a, b) => Expr::And(Box::new(r(a)?), Box::new(r(b)?)),
        Expr::Or(a, b) => Expr::Or(Box::new(r(a)?), Box::new(r(b)?)),
        Expr::Compare { op, left, right } => Expr::Compare {
            op: *op,
            left: Box::new(r(left)?),
            right: Box::new(r(right)?),
        },
        Expr::IsNull { expr, negated } => Expr::IsNull {
            expr: Box::new(r(expr)?),
            negated: *negated,
        },
        Expr::Like {
            expr,
            pattern,
            negated,
            insensitive,
        } => Expr::Like {
            expr: Box::new(r(expr)?),
            pattern: Box::new(r(pattern)?),
            negated: *negated,
            insensitive: *insensitive,
        },
        Expr::Coalesce(xs) => Expr::Coalesce(xs.iter().map(&r).collect::<Result<Vec<_>>>()?),
        Expr::Case { whens, default } => Expr::Case {
            whens: whens
                .iter()
                .map(|(c, x)| Ok((r(c)?, r(x)?)))
                .collect::<Result<Vec<_>>>()?,
            default: default.as_deref().map(&r).transpose()?.map(Box::new),
        },
        Expr::Call { name, args } => Expr::Call {
            name: name.clone(),
            args: args
                .iter()
                .map(&r)
                .collect::<Result<Vec<_>>>()?
                .into_boxed_slice(),
        },
        Expr::Arith { op, left, right } => Expr::Arith {
            op: *op,
            left: Box::new(r(left)?),
            right: Box::new(r(right)?),
        },
    })
}

/// Checagem estática: toda coluna fora de agregado precisa aparecer como chave de GROUP BY.
fn check_grouping(e: &Expr, keys: &[Expr], dep: &[String]) -> Result<()> {
    if keys.contains(e) {
        return Ok(());
    }
    let v = |x: &Expr| check_grouping(x, keys, dep);
    match e {
        Expr::Cast { expr, .. } => v(expr),
        Expr::Column(c) if dep.contains(c) => Ok(()),
        Expr::Column(c) => Err(column_outside_group(c)),
        Expr::Aggregate { arg: Some(a), .. }
            if any_node(a, &|x| matches!(x, Expr::Aggregate { .. })) =>
        {
            Err(Error::new(
                sqlstate::GROUPING_ERROR,
                "aggregate function calls cannot be nested",
            ))
        }
        Expr::Aggregate { .. } | Expr::Literal(_) | Expr::Param(_) | Expr::Default => Ok(()),
        Expr::Function(_) => Ok(()),
        Expr::Not(x) | Expr::IsNull { expr: x, .. } => v(x),
        Expr::And(a, b)
        | Expr::Or(a, b)
        | Expr::Compare {
            left: a, right: b, ..
        }
        | Expr::Arith {
            left: a, right: b, ..
        } => {
            v(a)?;
            v(b)
        }
        Expr::Like { expr, pattern, .. } => {
            v(expr)?;
            v(pattern)
        }
        Expr::Coalesce(xs) => xs.iter().try_for_each(v),
        Expr::Case { whens, default } => {
            for (c, x) in whens {
                v(c)?;
                v(x)?;
            }
            default.as_deref().map_or(Ok(()), v)
        }
        Expr::Call { args, .. } => args.iter().try_for_each(v),
        Expr::InSubquery { expr, .. } => v(expr),
        Expr::InList { expr, list, .. } => {
            v(expr)?;
            list.iter().try_for_each(v)
        }
    }
}

/// Confere a projeção, ORDER BY e DISTINCT ON contra as chaves de GROUP BY.
fn check_all(select: &Select, exprs: &[Expr], dep: &[String]) -> Result<()> {
    for e in exprs {
        check_grouping(e, &select.group_by, dep)?;
    }
    for o in &select.order_by {
        check_grouping(&o.expr, &select.group_by, dep)?;
    }
    if let Some(Distinct::DistinctOn(es)) = &select.distinct {
        for e in es {
            check_grouping(e, &select.group_by, dep)?;
        }
    }
    Ok(())
}

/// Regras de DISTINCT do Postgres, conferidas antes de avaliar nada.
fn check_distinct(select: &Select, exprs: &[Expr]) -> Result<()> {
    match &select.distinct {
        None => Ok(()),
        Some(Distinct::All) => {
            if select.order_by.iter().any(|o| !exprs.contains(&o.expr)) {
                return Err(Error::new(
                    sqlstate::INVALID_COLUMN_REFERENCE,
                    "for SELECT DISTINCT, ORDER BY expressions must appear in select list",
                ));
            }
            Ok(())
        }
        Some(Distinct::DistinctOn(es)) => {
            // Como no Postgres, o início do ORDER BY tem de ser feito só de expressões de
            // DISTINCT ON; se o ORDER BY tiver as `k` primeiras, elas são as da lista.
            let k = es.len();
            let order = &select.order_by;
            let start = &order[..k.min(order.len())];
            let wrong = start.iter().any(|o| !es.contains(&o.expr))
                || (order.len() >= k && es.iter().any(|e| !start.iter().any(|o| o.expr == *e)));
            if wrong {
                return Err(Error::new(
                    sqlstate::INVALID_COLUMN_REFERENCE,
                    "SELECT DISTINCT ON expressions must match initial ORDER BY expressions",
                ));
            }
            Ok(())
        }
    }
}

/// Ordenação efetiva. Com DISTINCT ON, as expressões que faltam no ORDER BY entram no fim, como
/// o Postgres faz: assim a linha escolhida por grupo de chaves é a primeira dessa ordem.
fn effective_order(select: &Select) -> Vec<OrderBy> {
    let mut order = select.order_by.clone();
    if let Some(Distinct::DistinctOn(es)) = &select.distinct {
        for e in es {
            if !order.iter().any(|o| o.expr == *e) {
                order.push(OrderBy {
                    expr: e.clone(),
                    desc: false,
                });
            }
        }
    }
    order
}

/// Monta as linhas de saída de cada contexto (linha ou grupo), ordena, remove repetidos e aplica
/// OFFSET e LIMIT. Igual para consultas agrupadas e não agrupadas.
fn finalize<C>(
    select: &Select,
    metas: Vec<ColumnMeta>,
    exprs: &[Expr],
    contexts: Vec<C>,
    evaluate: impl Fn(&Expr, &C) -> Result<Value>,
) -> Result<QueryResult> {
    let orders = effective_order(select);
    let mut entries: Vec<Item> = Vec::with_capacity(contexts.len());
    for c in &contexts {
        let output = exprs
            .iter()
            .map(|e| evaluate(e, c))
            .collect::<Result<Vec<_>>>()?;
        let order = orders
            .iter()
            .map(|o| evaluate(&o.expr, c))
            .collect::<Result<Vec<_>>>()?;
        let is_distinct = match &select.distinct {
            Some(Distinct::DistinctOn(es)) => es
                .iter()
                .map(|e| evaluate(e, c))
                .collect::<Result<Vec<_>>>()?,
            _ => Vec::new(),
        };
        entries.push((output, order, is_distinct));
    }

    // A ordenação é estável: empates mantêm a ordem de entrada.
    if !orders.is_empty() {
        let mut failure = None;
        entries.sort_by(|a, b| {
            let ord: Ordering = compare_keys(&a.1, &b.1, &orders, &mut failure);
            ord
        });
        if let Some(err) = failure {
            return Err(err);
        }
    }

    // DISTINCT remove as repetidas e fica com a primeira de cada chave.
    match &select.distinct {
        None => {}
        Some(Distinct::All) => {
            let mut seen = HashSet::new();
            entries.retain(|it| seen.insert(key_of(&it.0)));
        }
        Some(Distinct::DistinctOn(_)) => {
            let mut seen = HashSet::new();
            entries.retain(|it| seen.insert(key_of(&it.2)));
        }
    }

    let offset = constant_count(select.offset.as_ref(), "2201X", "OFFSET")?.unwrap_or(0);
    let limit = constant_count(select.limit.as_ref(), "2201W", "LIMIT")?.unwrap_or(usize::MAX);
    let rows: Vec<Vec<Value>> = entries
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(|it| it.0)
        .collect();
    let n = rows.len();
    Ok(QueryResult {
        columns: metas,
        rows,
        command_tag: format!("SELECT {n}"),
    })
}

/// Chave de igualdade para DISTINCT e GROUP BY: NULL é igual a NULL, como nesses dois casos.
fn key_of(values: &[Value]) -> Vec<Option<IndexKey>> {
    values.iter().map(IndexKey::stored).collect()
}

fn column_outside_group(name: &str) -> Error {
    Error::new(
        sqlstate::GROUPING_ERROR,
        format!(
            "column \"{name}\" must appear in the GROUP BY clause or be used in an aggregate function"
        ),
    )
}
