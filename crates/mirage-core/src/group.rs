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
pub(crate) struct Grupo<'a> {
    chave: Vec<Value>,
    linhas: Vec<&'a Vec<Value>>,
}

/// Uma linha de saída antes do corte: a projeção, as chaves de ORDER BY e as de DISTINCT ON.
type Item = (Vec<Value>, Vec<Value>, Vec<Value>);

/// Consulta sem GROUP BY mas com agregado ou HAVING: uma linha de saída, sobre todas as linhas
/// filtradas.
pub(crate) fn concluir_agrupado(
    select: &Select,
    table: Option<&Table>,
    metas: Vec<ColumnMeta>,
    exprs: Vec<Expr>,
    cols: &[Column],
    linhas: Vec<&Vec<Value>>,
) -> Result<QueryResult> {
    checar_distinct(select, &exprs)?;
    let dep = dependentes(select, table);
    verificar_todas(select, &exprs, &dep)?;

    let grupos = agrupar(select, linhas, cols)?;
    let ctx = Ctx {
        select,
        dep: &dep,
        cols,
    };
    let grupos = match &select.having {
        None => grupos,
        Some(h) => {
            verificar_agrupamento(h, &select.group_by, &dep)?;
            let mut mantidos = Vec::new();
            for g in grupos {
                if passes(&ctx.avaliar(h, &g)?) {
                    mantidos.push(g);
                }
            }
            mantidos
        }
    };
    finalizar(select, metas, &exprs, grupos, |e, g| ctx.avaliar(e, g))
}

/// Contexto fixo de uma consulta agrupada.
struct Ctx<'a> {
    select: &'a Select,
    /// Colunas que dependem da chave primária agrupada (valem o valor da primeira linha).
    dep: &'a [String],
    cols: &'a [Column],
}

impl Ctx<'_> {
    fn avaliar(&self, e: &Expr, grupo: &Grupo) -> Result<Value> {
        let trocada = substituir(e, self, grupo)?;
        eval(&trocada, &[], &[])
    }
}

/// Com GROUP BY da chave primária de uma tabela, o Postgres aceita as outras colunas dela, pois
/// cada grupo tem uma linha só. Só vale para tabela única (a vista de JOIN não tem chave).
fn dependentes(select: &Select, table: Option<&Table>) -> Vec<String> {
    let Some(t) = table else { return Vec::new() };
    let Some(pk) = t.pk_column() else {
        return Vec::new();
    };
    let nome_pk = &t.columns[pk].name;
    let agrupa_pela_pk = select
        .group_by
        .iter()
        .any(|g| matches!(g, Expr::Column(c) if c == nome_pk));
    if agrupa_pela_pk {
        t.columns.iter().map(|c| c.name.clone()).collect()
    } else {
        Vec::new()
    }
}

/// Consulta sem agregação, com DISTINCT ou DISTINCT ON. Cada linha vira um contexto.
pub(crate) fn concluir_linhas(
    select: &Select,
    metas: Vec<ColumnMeta>,
    exprs: Vec<Expr>,
    cols: &[Column],
    linhas: Vec<&Vec<Value>>,
) -> Result<QueryResult> {
    checar_distinct(select, &exprs)?;
    finalizar(select, metas, &exprs, linhas, |e, row| eval(e, row, cols))
}

/// Forma as linhas em grupos pelas chaves de GROUP BY, na ordem da primeira ocorrência. Sem
/// GROUP BY há um grupo só, que existe mesmo sem linhas (é o que faz `count(*)` dar 0).
fn agrupar<'a>(
    select: &Select,
    linhas: Vec<&'a Vec<Value>>,
    cols: &[Column],
) -> Result<Vec<Grupo<'a>>> {
    if select.group_by.is_empty() {
        return Ok(vec![Grupo {
            chave: Vec::new(),
            linhas,
        }]);
    }
    // NULL é um grupo como qualquer outro valor: `IndexKey::stored` dá `None` só para NULL.
    let mut indice: HashMap<Vec<Option<IndexKey>>, usize> = HashMap::new();
    let mut grupos: Vec<Grupo<'a>> = Vec::new();
    for linha in linhas {
        let chave = select
            .group_by
            .iter()
            .map(|g| eval(g, linha, cols))
            .collect::<Result<Vec<Value>>>()?;
        let id = chave_de(&chave);
        match indice.get(&id) {
            Some(&i) => grupos[i].linhas.push(linha),
            None => {
                indice.insert(id, grupos.len());
                grupos.push(Grupo {
                    chave,
                    linhas: vec![linha],
                });
            }
        }
    }
    Ok(grupos)
}

/// Avalia uma expressão para um grupo: troca as chaves e os agregados por valores e calcula.
fn substituir(e: &Expr, ctx: &Ctx, grupo: &Grupo) -> Result<Expr> {
    let chaves = &ctx.select.group_by;
    if let Some(i) = chaves.iter().position(|k| k == e) {
        return Ok(Expr::Literal(grupo.chave[i].clone()));
    }
    let r = |x: &Expr| substituir(x, ctx, grupo);
    Ok(match e {
        Expr::Cast { expr, ty } => Expr::Cast {
            expr: Box::new(r(expr)?),
            ty: *ty,
        },
        Expr::Aggregate { func, arg } => {
            Expr::Literal(aggregate(*func, arg.as_deref(), &grupo.linhas, ctx.cols)?)
        }
        Expr::Column(c) if ctx.dep.contains(c) => {
            // Dependente da chave: a linha do grupo é uma só, então vale a primeira.
            let i = ctx.cols.iter().position(|col| col.name == *c);
            let valor = match (i, grupo.linhas.first()) {
                (Some(i), Some(linha)) => linha[i].clone(),
                _ => Value::Null,
            };
            Expr::Literal(valor)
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
        Expr::Column(c) => return Err(coluna_fora_do_grupo(c)),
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
fn verificar_agrupamento(e: &Expr, chaves: &[Expr], dep: &[String]) -> Result<()> {
    if chaves.contains(e) {
        return Ok(());
    }
    let v = |x: &Expr| verificar_agrupamento(x, chaves, dep);
    match e {
        Expr::Cast { expr, .. } => v(expr),
        Expr::Column(c) if dep.contains(c) => Ok(()),
        Expr::Column(c) => Err(coluna_fora_do_grupo(c)),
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
fn verificar_todas(select: &Select, exprs: &[Expr], dep: &[String]) -> Result<()> {
    for e in exprs {
        verificar_agrupamento(e, &select.group_by, dep)?;
    }
    for o in &select.order_by {
        verificar_agrupamento(&o.expr, &select.group_by, dep)?;
    }
    if let Some(Distinct::Em(es)) = &select.distinct {
        for e in es {
            verificar_agrupamento(e, &select.group_by, dep)?;
        }
    }
    Ok(())
}

/// Regras de DISTINCT do Postgres, conferidas antes de avaliar nada.
fn checar_distinct(select: &Select, exprs: &[Expr]) -> Result<()> {
    match &select.distinct {
        None => Ok(()),
        Some(Distinct::Todos) => {
            if select.order_by.iter().any(|o| !exprs.contains(&o.expr)) {
                return Err(Error::new(
                    sqlstate::INVALID_COLUMN_REFERENCE,
                    "for SELECT DISTINCT, ORDER BY expressions must appear in select list",
                ));
            }
            Ok(())
        }
        Some(Distinct::Em(es)) => {
            // Como no Postgres, o início do ORDER BY tem de ser feito só de expressões de
            // DISTINCT ON; se o ORDER BY tiver as `k` primeiras, elas são as da lista.
            let k = es.len();
            let ordem = &select.order_by;
            let inicio = &ordem[..k.min(ordem.len())];
            let errado = inicio.iter().any(|o| !es.contains(&o.expr))
                || (ordem.len() >= k && es.iter().any(|e| !inicio.iter().any(|o| o.expr == *e)));
            if errado {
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
fn ordem_efetiva(select: &Select) -> Vec<OrderBy> {
    let mut ordem = select.order_by.clone();
    if let Some(Distinct::Em(es)) = &select.distinct {
        for e in es {
            if !ordem.iter().any(|o| o.expr == *e) {
                ordem.push(OrderBy {
                    expr: e.clone(),
                    desc: false,
                });
            }
        }
    }
    ordem
}

/// Monta as linhas de saída de cada contexto (linha ou grupo), ordena, remove repetidos e aplica
/// OFFSET e LIMIT. Igual para consultas agrupadas e não agrupadas.
fn finalizar<C>(
    select: &Select,
    metas: Vec<ColumnMeta>,
    exprs: &[Expr],
    contextos: Vec<C>,
    avaliar: impl Fn(&Expr, &C) -> Result<Value>,
) -> Result<QueryResult> {
    let ordens = ordem_efetiva(select);
    let mut itens: Vec<Item> = Vec::with_capacity(contextos.len());
    for c in &contextos {
        let saida = exprs
            .iter()
            .map(|e| avaliar(e, c))
            .collect::<Result<Vec<_>>>()?;
        let ordem = ordens
            .iter()
            .map(|o| avaliar(&o.expr, c))
            .collect::<Result<Vec<_>>>()?;
        let distinto = match &select.distinct {
            Some(Distinct::Em(es)) => es
                .iter()
                .map(|e| avaliar(e, c))
                .collect::<Result<Vec<_>>>()?,
            _ => Vec::new(),
        };
        itens.push((saida, ordem, distinto));
    }

    // A ordenação é estável: empates mantêm a ordem de entrada.
    if !ordens.is_empty() {
        let mut failure = None;
        itens.sort_by(|a, b| {
            let ord: Ordering = compare_keys(&a.1, &b.1, &ordens, &mut failure);
            ord
        });
        if let Some(err) = failure {
            return Err(err);
        }
    }

    // DISTINCT remove as repetidas e fica com a primeira de cada chave.
    match &select.distinct {
        None => {}
        Some(Distinct::Todos) => {
            let mut vistos = HashSet::new();
            itens.retain(|it| vistos.insert(chave_de(&it.0)));
        }
        Some(Distinct::Em(_)) => {
            let mut vistos = HashSet::new();
            itens.retain(|it| vistos.insert(chave_de(&it.2)));
        }
    }

    let offset = constant_count(select.offset.as_ref(), "2201X", "OFFSET")?.unwrap_or(0);
    let limit = constant_count(select.limit.as_ref(), "2201W", "LIMIT")?.unwrap_or(usize::MAX);
    let rows: Vec<Vec<Value>> = itens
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
fn chave_de(valores: &[Value]) -> Vec<Option<IndexKey>> {
    valores.iter().map(IndexKey::stored).collect()
}

fn coluna_fora_do_grupo(nome: &str) -> Error {
    Error::new(
        sqlstate::GROUPING_ERROR,
        format!(
            "column \"{nome}\" must appear in the GROUP BY clause or be used in an aggregate function"
        ),
    )
}
