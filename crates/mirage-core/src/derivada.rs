//! Tabelas derivadas: `FROM (SELECT ...) AS x`, `JOIN (SELECT ...) AS x` e `UNION ALL` dentro
//! delas. Antes de executar um comando, cada derivada é calculada e registrada no próprio
//! `Database`, num schema reservado. A consulta de fora então a lê como uma tabela comum: JOIN,
//! IN e as checagens do executor funcionam sem mudança. O registro some ao fim do comando.

use std::borrow::Cow;
use std::collections::BTreeMap;

use crate::catalog::{Column, DERIVADA_SCHEMA, Database, Table, TableName};
use crate::error::{Error, Result, sqlstate};
use crate::exec::{executar, projection};
use crate::join::resolver_consulta_com;
use crate::plan::{
    ColumnMeta, Consulta, Expr, QueryResult, Select, SelectItem, Statement, for_each_expr_mut,
    for_each_root_mut, visit_mut,
};
use crate::session::Session;
use crate::types::{DataType, Value};

/// Tabela de uma fonte: a derivada (pelo nome reservado) ou uma tabela do banco.
pub(crate) fn busca<'a>(
    db: &'a Database,
    tabelas: &'a BTreeMap<String, Table>,
    session: &Session,
    nome: &TableName,
) -> Result<Cow<'a, Table>> {
    if nome.schema.as_deref() == Some(DERIVADA_SCHEMA) {
        return tabelas
            .get(&nome.name)
            .map(Cow::Borrowed)
            .ok_or_else(|| Error::new(sqlstate::UNDEFINED_TABLE, "tabela derivada sumiu"));
    }
    db.table_to_read(nome, session.search_path(), session.database())
}

/// Forma do comando para a inferência de parâmetros: as derivadas trocadas por tabelas de nome
/// reservado, com as colunas calculadas e sem linhas. `extras` são as consultas das derivadas,
/// que também têm parâmetros a inferir.
pub(crate) struct Estatica {
    pub stmt: Statement,
    pub tabelas: BTreeMap<String, Table>,
    pub extras: Vec<Select>,
}

/// `None` quando o comando não tem derivada.
pub(crate) fn estatica(
    stmt: &Statement,
    db: &Database,
    session: &Session,
) -> Result<Option<Estatica>> {
    let Statement::Select(s) = stmt else {
        return Ok(None);
    };
    if !tem_derivada(s) {
        return Ok(None);
    }
    let mut forma = Statement::Select(s.clone());
    let mut tabelas = BTreeMap::new();
    let mut extras = Vec::new();
    if let Statement::Select(sel) = &mut forma {
        estatica_select(sel, &mut tabelas, &mut extras, db, session)?;
    }
    Ok(Some(Estatica {
        stmt: forma,
        tabelas,
        extras,
    }))
}

fn estatica_select(
    s: &mut Select,
    tabelas: &mut BTreeMap<String, Table>,
    extras: &mut Vec<Select>,
    db: &Database,
    session: &Session,
) -> Result<()> {
    if let Some(c) = s.from_sub.take() {
        s.from = Some(estatica_consulta(&c, tabelas, extras, db, session)?);
    }
    for join in &mut s.joins {
        if let Some(c) = join.sub.take() {
            join.table = estatica_consulta(&c, tabelas, extras, db, session)?;
        }
    }
    let mut erro = None;
    for_each_root_mut(s, &mut |top| {
        visit_mut(top, &mut |e| {
            if erro.is_none()
                && let Expr::InSubquery { select, .. } = e
                && let Err(err) = estatica_select(select, tabelas, extras, db, session)
            {
                erro = Some(err);
            }
        });
    });
    erro.map_or(Ok(()), Err)
}

fn estatica_consulta(
    c: &Consulta,
    tabelas: &mut BTreeMap<String, Table>,
    extras: &mut Vec<Select>,
    db: &Database,
    session: &Session,
) -> Result<TableName> {
    let metas = match c {
        Consulta::Select(s) => {
            let mut s = (**s).clone();
            estatica_select(&mut s, tabelas, extras, db, session)?;
            let metas = metas_de(&s, tabelas, db, session)?;
            extras.push(s);
            metas
        }
        Consulta::UniaoTodos(ramos) => {
            let mut por_ramo = Vec::with_capacity(ramos.len());
            for ramo in ramos {
                let mut s = ramo.clone();
                estatica_select(&mut s, tabelas, extras, db, session)?;
                por_ramo.push((metas_de(&s, tabelas, db, session)?, desconhecidos(&s)));
                extras.push(s);
            }
            let tipos = tipo_uniao(&por_ramo)?;
            por_ramo
                .first()
                .map(|(m, _)| m.clone())
                .unwrap_or_default()
                .into_iter()
                .zip(tipos)
                .map(|(m, ty)| ColumnMeta { name: m.name, ty })
                .collect()
        }
    };
    let colunas: Vec<Column> = metas
        .iter()
        .map(|m| Column::new(&m.name, m.ty, false))
        .collect();
    let nome = format!("d{}", tabelas.len() + 1);
    let mut tabela = Table::derivada(colunas, Vec::new());
    tabela.name = nome.clone();
    tabelas.insert(nome.clone(), tabela);
    Ok(TableName {
        schema: Some(DERIVADA_SCHEMA.to_owned()),
        name: nome,
    })
}

/// Colunas que a consulta devolve, sem executá-la.
pub(crate) fn metas_de(
    s: &Select,
    tabelas: &BTreeMap<String, Table>,
    db: &Database,
    session: &Session,
) -> Result<Vec<ColumnMeta>> {
    let busca_nome = |n: &TableName| busca(db, tabelas, session, n);
    if s.joins.is_empty() {
        let origem = match &s.from {
            Some(n) => Some(busca_nome(n)?),
            None => None,
        };
        return Ok(projection(s, origem.as_deref())?.0);
    }
    let (resolvida, juncao) = resolver_consulta_com(s, &busca_nome, session)?;
    Ok(projection(&resolvida, Some(&juncao.vista))?.0)
}

/// Calcula as derivadas de um comando, em todos os lugares onde elas podem aparecer.
pub(crate) fn materializar_stmt(
    stmt: &mut Statement,
    db: &mut Database,
    session: &mut Session,
) -> Result<()> {
    match stmt {
        Statement::Select(s) => materializar_select(s, db, session),
        Statement::Update { from, .. } => {
            if let Some(origem) = from
                && let Some(c) = origem.sub.take()
            {
                origem.table = materializar_consulta(&c, db, session)?;
            }
            let mut erro = None;
            for_each_expr_mut(stmt, &mut |top| {
                if erro.is_none()
                    && let Err(e) = materializar_expr(top, db, session)
                {
                    erro = Some(e);
                }
            });
            erro.map_or(Ok(()), Err)
        }
        outro => {
            let mut erro = None;
            for_each_expr_mut(outro, &mut |top| {
                if erro.is_none()
                    && let Err(e) = materializar_expr(top, db, session)
                {
                    erro = Some(e);
                }
            });
            erro.map_or(Ok(()), Err)
        }
    }
}

/// Troca as derivadas do SELECT (FROM, JOINs e subconsultas de IN) por tabelas registradas.
pub(crate) fn materializar_select(
    s: &mut Select,
    db: &mut Database,
    session: &mut Session,
) -> Result<()> {
    if let Some(consulta) = s.from_sub.take() {
        s.from = Some(materializar_consulta(&consulta, db, session)?);
    }
    for join in &mut s.joins {
        if let Some(consulta) = join.sub.take() {
            join.table = materializar_consulta(&consulta, db, session)?;
        }
    }
    let mut erro = None;
    for_each_root_mut(s, &mut |top| {
        if erro.is_none()
            && let Err(e) = materializar_expr(top, db, session)
        {
            erro = Some(e);
        }
    });
    erro.map_or(Ok(()), Err)
}

/// Subconsultas de IN dentro de uma expressão. O IN em si é avaliado depois, pelo executor;
/// aqui só se materializam as derivadas que ele contém.
fn materializar_expr(e: &mut Expr, db: &mut Database, session: &mut Session) -> Result<()> {
    let mut erro = None;
    visit_mut(e, &mut |node| {
        if erro.is_none()
            && let Expr::InSubquery { select, .. } = node
            && let Err(err) = materializar_select(select, db, session)
        {
            erro = Some(err);
        }
    });
    erro.map_or(Ok(()), Err)
}

/// Executa a consulta da derivada, registra o resultado como tabela e devolve o nome dela.
fn materializar_consulta(
    consulta: &Consulta,
    db: &mut Database,
    session: &mut Session,
) -> Result<TableName> {
    let (colunas, linhas) = match consulta {
        Consulta::Select(s) => {
            let r = executar_select(s, db, session)?;
            (r.columns, r.rows)
        }
        Consulta::UniaoTodos(ramos) => uniao_todos(ramos, db, session)?,
    };
    let colunas: Vec<Column> = colunas
        .iter()
        .map(|c| Column::new(&c.name, c.ty, false))
        .collect();
    Ok(db.registrar_derivada(Table::derivada(colunas, linhas)))
}

/// `UNION ALL`: concatena os ramos. O tipo de cada coluna sai de todos os ramos (ver
/// `tipo_uniao`), e as linhas são convertidas para ele.
fn uniao_todos(
    ramos: &[Select],
    db: &mut Database,
    session: &mut Session,
) -> Result<(Vec<ColumnMeta>, Vec<Vec<Value>>)> {
    let mut resultados = Vec::with_capacity(ramos.len());
    for ramo in ramos {
        let r = executar_select(ramo, db, session)?;
        resultados.push((r, desconhecidos(ramo)));
    }
    let metas: Vec<(Vec<ColumnMeta>, Vec<bool>)> = resultados
        .iter()
        .map(|(r, d)| (r.columns.clone(), d.clone()))
        .collect();
    let tipos = tipo_uniao(&metas)?;
    let colunas = resultados
        .first()
        .map(|(r, _)| r.columns.clone())
        .unwrap_or_default();
    let mut linhas = Vec::new();
    for (r, _) in resultados {
        for linha in r.rows {
            let convertida = linha
                .into_iter()
                .zip(&tipos)
                .map(|(v, ty)| v.coerce_to(*ty))
                .collect::<Result<Vec<_>>>()?;
            linhas.push(convertida);
        }
    }
    let colunas = colunas
        .into_iter()
        .zip(tipos)
        .map(|(c, ty)| ColumnMeta { name: c.name, ty })
        .collect();
    Ok((colunas, linhas))
}

/// Colunas do ramo que são literal desconhecido: `NULL`, texto entre aspas, ou `$n` sem tipo. No
/// PG, um desconhecido assume o tipo da outra coluna do UNION.
fn desconhecidos(s: &Select) -> Vec<bool> {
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
pub(crate) fn tipo_uniao(ramos: &[(Vec<ColumnMeta>, Vec<bool>)]) -> Result<Vec<DataType>> {
    let n = ramos.first().map_or(0, |(c, _)| c.len());
    if ramos.iter().any(|(c, _)| c.len() != n) {
        return Err(Error::new(
            sqlstate::SYNTAX_ERROR,
            "each UNION query must have the same number of columns",
        ));
    }
    let mut tipos = Vec::with_capacity(n);
    for i in 0..n {
        let mut tipo: Option<DataType> = None;
        for (colunas, desc) in ramos {
            if desc.get(i).copied().unwrap_or(false) {
                continue;
            }
            let t = colunas[i].ty;
            tipo = Some(match tipo {
                None => t,
                Some(a) => combinar(a, t)?,
            });
        }
        tipos.push(tipo.unwrap_or(DataType::Text));
    }
    Ok(tipos)
}

fn combinar(a: DataType, b: DataType) -> Result<DataType> {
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
fn executar_select(s: &Select, db: &mut Database, session: &mut Session) -> Result<QueryResult> {
    let mut s = s.clone();
    materializar_select(&mut s, db, session)?;
    executar(db, session, Statement::Select(Box::new(s)))
}

fn tem_derivada(s: &Select) -> bool {
    if s.from_sub.is_some() || s.joins.iter().any(|j| j.sub.is_some()) {
        return true;
    }
    let mut copia = s.clone();
    let mut achou = false;
    for_each_root_mut(&mut copia, &mut |top| {
        visit_mut(top, &mut |e| {
            if let Expr::InSubquery { select, .. } = e
                && tem_derivada(select)
            {
                achou = true;
            }
        });
    });
    achou
}
