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
pub(crate) struct Fonte {
    pub alias: String,
    /// Posição da primeira coluna desta fonte na tabela virtual.
    pub offset: usize,
    pub largura: usize,
    pub colunas: Vec<String>,
}

/// Resultado da resolução: as fontes e a tabela virtual com colunas `alias.coluna`.
pub(crate) struct Juncao {
    pub vista: Table,
    pub fontes: Vec<Fonte>,
}

/// Resolve uma consulta com JOIN. Devolve a consulta com nomes canônicos e a tabela virtual.
/// Chamar só com `select.joins` não vazio. Idempotente: resolver de novo dá o mesmo resultado.
pub(crate) fn resolver_consulta(
    select: &Select,
    db: &Database,
    session: &Session,
) -> Result<(Select, Juncao)> {
    resolver_consulta_com(
        select,
        &|n| db.table_to_read(n, session.search_path(), session.database()),
        session,
    )
}

/// Igual a `resolver_consulta`, com as tabelas vindas de `busca`. O inferidor de parâmetros usa
/// isso para enxergar as tabelas derivadas antes de elas serem calculadas.
pub(crate) fn resolver_consulta_com<'a>(
    select: &Select,
    busca: &dyn Fn(&TableName) -> Result<Cow<'a, Table>>,
    _session: &Session,
) -> Result<(Select, Juncao)> {
    let base = select
        .from
        .clone()
        .ok_or_else(|| Error::new(sqlstate::SYNTAX_ERROR, "JOIN sem tabela no FROM"))?;

    let mut entradas: Vec<(TableName, Option<String>)> = vec![(base, select.from_alias.clone())];
    entradas.extend(
        select
            .joins
            .iter()
            .map(|j| (j.table.clone(), j.alias.clone())),
    );

    let mut fontes: Vec<Fonte> = Vec::new();
    let mut colunas_vista: Vec<Column> = Vec::new();
    for (name, alias) in entradas {
        let t = busca(&name)?;
        let alias = alias.unwrap_or_else(|| name.name.clone());
        if fontes.iter().any(|f| f.alias == alias) {
            return Err(Error::new(
                sqlstate::DUPLICATE_ALIAS,
                format!("table name \"{alias}\" specified more than once"),
            ));
        }
        let offset = colunas_vista.len();
        for c in &t.columns {
            colunas_vista.push(Column {
                name: format!("{alias}.{}", c.name),
                ..c.clone()
            });
        }
        fontes.push(Fonte {
            alias,
            offset,
            largura: t.columns.len(),
            colunas: t.columns.iter().map(|c| c.name.clone()).collect(),
        });
    }

    let mut s = select.clone();
    let total = fontes.len();

    // `*` e `alias.*` viram a lista explícita de colunas de cada fonte.
    let mut projecao = Vec::with_capacity(s.projection.len());
    for item in std::mem::take(&mut s.projection) {
        match item {
            SelectItem::Wildcard => {
                for f in &fontes {
                    projecao.extend(colunas_da_fonte(f));
                }
            }
            SelectItem::QualifiedWildcard(alias) => {
                let f = fonte_por_alias(&fontes, &alias)?;
                projecao.extend(colunas_da_fonte(f));
            }
            SelectItem::Expr { mut expr, alias } => {
                reescrever(&mut expr, &fontes[..total])?;
                projecao.push(SelectItem::Expr { expr, alias });
            }
        }
    }
    s.projection = projecao;

    if let Some(f) = &mut s.filter {
        reescrever(f, &fontes[..total])?;
    }
    // ORDER BY com nome sem qualificador: o nome de saída tem precedência sobre a coluna de
    // entrada, como no Postgres. Ex.: `SELECT pm.* ... ORDER BY name` com `name` em duas tabelas.
    for o in &mut s.order_by {
        if let Expr::Column(nome) = &o.expr
            && !nome.contains('.')
            && let Some(saida) = expr_de_saida(&s.projection, nome)?
        {
            o.expr = saida;
            continue;
        }
        reescrever(&mut o.expr, &fontes[..total])?;
    }
    // Cada `ON` só enxerga as fontes até a própria junção, como no Postgres.
    for (j, join) in s.joins.iter_mut().enumerate() {
        if let Some(on) = &mut join.on {
            reescrever(on, &fontes[..j + 2])?;
        }
    }
    for g in &mut s.group_by {
        reescrever(g, &fontes[..total])?;
    }
    if let Some(h) = &mut s.having {
        reescrever(h, &fontes[..total])?;
    }
    if let Some(Distinct::Em(exprs)) = &mut s.distinct {
        for e in exprs {
            reescrever(e, &fontes[..total])?;
        }
    }

    let vista = Table::vista(colunas_vista);
    Ok((s, Juncao { vista, fontes }))
}

/// Forma resolvida de um statement. Só SELECT com JOIN muda.
pub(crate) fn resolver_stmt(
    stmt: Statement,
    db: &Database,
    session: &Session,
) -> Result<Statement> {
    match stmt {
        Statement::Select(s) if !s.joins.is_empty() => Ok(Statement::Select(Box::new(
            resolver_consulta(&s, db, session)?.0,
        ))),
        outro => Ok(outro),
    }
}

/// Junta as linhas das fontes na ordem do FROM. Laço aninhado: O(n × m) por JOIN.
pub(crate) fn linhas_juntadas(
    select: &Select,
    juncao: &Juncao,
    db: &Database,
    session: &Session,
) -> Result<Vec<Vec<Value>>> {
    let base = select
        .from
        .as_ref()
        .ok_or_else(|| Error::new(sqlstate::SYNTAX_ERROR, "JOIN sem tabela no FROM"))?;
    let t0 = db.table_to_read(base, session.search_path(), session.database())?;
    let mut linhas: Vec<Vec<Value>> = t0.rows().to_vec();

    for (j, join) in select.joins.iter().enumerate() {
        let t = db.table_to_read(&join.table, session.search_path(), session.database())?;
        let f = &juncao.fontes[j + 1];
        let ate = f.offset + f.largura;
        let cols = &juncao.vista.columns[..ate];
        let mut novas: Vec<Vec<Value>> = Vec::new();
        for esq in &linhas {
            let mut casou = false;
            for dir in t.rows() {
                let mut junta = Vec::with_capacity(ate);
                junta.extend_from_slice(esq);
                junta.extend_from_slice(dir);
                let ok = match &join.on {
                    None => true,
                    Some(on) => passes(&eval(on, &junta, cols)?),
                };
                if ok {
                    casou = true;
                    novas.push(junta);
                }
            }
            if !casou && join.kind == JoinKind::Left {
                let mut junta = esq.clone();
                junta.extend(std::iter::repeat_n(Value::Null, f.largura));
                novas.push(junta);
            }
        }
        linhas = novas;
    }
    Ok(linhas)
}

/// Expressão do item de projeção cujo nome de saída é `nome`. Igual em todos os itens que casam;
/// itens diferentes com o mesmo nome dão `42702`, como no Postgres.
fn expr_de_saida(projecao: &[SelectItem], nome: &str) -> Result<Option<Expr>> {
    let mut achadas: Vec<&Expr> = Vec::new();
    for item in projecao {
        if let SelectItem::Expr { expr, alias } = item {
            let nome_saida = match (alias, expr) {
                (Some(a), _) => a.as_str(),
                (None, Expr::Column(c)) => c.rsplit('.').next().unwrap_or(c),
                _ => continue,
            };
            if nome_saida == nome {
                achadas.push(expr);
            }
        }
    }
    match achadas.split_first() {
        None => Ok(None),
        Some((primeira, resto)) => {
            if resto.iter().any(|e| e != primeira) {
                return Err(Error::new(
                    sqlstate::AMBIGUOUS_COLUMN,
                    format!("ORDER BY \"{nome}\" is ambiguous"),
                ));
            }
            Ok(Some((*primeira).clone()))
        }
    }
}

fn colunas_da_fonte(f: &Fonte) -> Vec<SelectItem> {
    f.colunas
        .iter()
        .map(|c| SelectItem::Expr {
            expr: Expr::Column(format!("{}.{c}", f.alias)),
            alias: None,
        })
        .collect()
}

fn fonte_por_alias<'a>(fontes: &'a [Fonte], alias: &str) -> Result<&'a Fonte> {
    fontes.iter().find(|f| f.alias == alias).ok_or_else(|| {
        Error::new(
            sqlstate::UNDEFINED_TABLE,
            format!("missing FROM-clause entry for table \"{alias}\""),
        )
    })
}

/// Reescreve as colunas de uma expressão para a forma `alias.coluna`.
fn reescrever(e: &mut Expr, fontes: &[Fonte]) -> Result<()> {
    let mut erro = None;
    visit_mut(e, &mut |node| {
        if erro.is_some() {
            return;
        }
        if let Expr::Column(nome) = node {
            match resolver_nome(nome, fontes) {
                Ok(novo) => *nome = novo,
                Err(err) => erro = Some(err),
            }
        }
    });
    erro.map_or(Ok(()), Err)
}

fn resolver_nome(nome: &str, fontes: &[Fonte]) -> Result<String> {
    if let Some((alias, coluna)) = nome.split_once('.') {
        let f = fonte_por_alias(fontes, alias)?;
        if !f.colunas.iter().any(|c| c == coluna) {
            return Err(Error::new(
                sqlstate::UNDEFINED_COLUMN,
                format!("column \"{nome}\" does not exist"),
            ));
        }
        return Ok(nome.to_owned());
    }
    let achadas: Vec<&Fonte> = fontes
        .iter()
        .filter(|f| f.colunas.iter().any(|c| c == nome))
        .collect();
    match achadas.as_slice() {
        [] => Err(Error::new(
            sqlstate::UNDEFINED_COLUMN,
            format!("column \"{nome}\" does not exist"),
        )),
        [f] => Ok(format!("{}.{nome}", f.alias)),
        _ => Err(Error::new(
            sqlstate::AMBIGUOUS_COLUMN,
            format!("column reference \"{nome}\" is ambiguous"),
        )),
    }
}
