//! Preparação de comandos com parâmetros `$n`: inferência de tipos e `bind`.
//!
//! Os tipos dos parâmetros são fixados no `prepare`, como no Postgres. A ordem da
//! regra é: tipo declarado; coluna alvo do `INSERT`; o outro lado de uma comparação;
//! `int8` em `LIMIT`/`OFFSET`; `bool` em `NOT`/`AND`/`OR`; senão `text`.

use std::borrow::Cow;
use std::collections::BTreeMap;

use crate::catalog::{Database, Table, TableName};
use crate::derived;
use crate::error::{Error, Result, sqlstate};
use crate::plan::{
    AggFunc, ConflictAction, Distinct, Expr, Query, Select, SelectItem, Statement,
    for_each_expr_mut, for_each_root_mut,
};
use crate::session::Session;
use crate::types::{DataType, Value};

/// Comando preparado: a forma original, com `$n`, e o tipo de cada parâmetro.
#[derive(Debug, Clone, PartialEq)]
pub struct Prepared {
    pub stmt: Statement,
    /// `param_types[i]` é o tipo de `$(i+1)`.
    pub param_types: Vec<DataType>,
}

/// Prepara um comando. `declared` traz os tipos informados pelo cliente (`None` = a inferir).
pub fn prepare(
    db: &Database,
    session: &Session,
    stmt: Statement,
    declared: &[Option<DataType>],
) -> Result<Prepared> {
    let db = session.visible(db);
    let path = session.search_path();
    let mut inf = Inference::default();

    // Derivadas: a inferência anda sobre a forma com tabelas de nome reservado (colunas
    // calculadas, sem linhas). O comando preparado continua com as derivadas originais.
    let static_value = derived::static_value(&stmt, db, session)?;
    let shape: &Statement = static_value.as_ref().map_or(&stmt, |e| &e.stmt);
    let empty = BTreeMap::new();
    let tables = static_value.as_ref().map_or(&empty, |e| &e.tables);
    let search = |n: &TableName| derived::search(db, tables, session, n);

    // Com RETURNING, a inferência percorre o comando interno e depois a projeção.
    let (internal, return_value) = match shape {
        Statement::Returning { stmt, items } => (stmt.as_ref(), Some(items.as_slice())),
        other => (other, None),
    };
    match internal {
        Statement::Select(original) => {
            infer_select(&mut inf, original, &search, session)?;
        }
        Statement::Insert {
            table: name,
            columns,
            rows,
            on_conflict,
        } => {
            let table = db.table(name, path)?;
            let targets: Vec<Option<DataType>> = match columns {
                None => table.columns.iter().map(|c| Some(c.ty)).collect(),
                Some(names) => names
                    .iter()
                    .map(|n| table.column_index(n).map(|i| table.columns[i].ty))
                    .collect(),
            };
            for row in rows {
                for (i, e) in row.iter().enumerate() {
                    inf.walk(e, None, targets.get(i).copied().flatten());
                }
            }
            if let Some(ConflictAction::DoUpdate(assignment_list)) =
                on_conflict.as_ref().map(|c| &c.action)
            {
                for (col, e) in assignment_list {
                    let ty = table.column_index(col).map(|i| table.columns[i].ty);
                    inf.walk(e, Some(table), ty);
                }
            }
        }
        Statement::Update {
            table: name,
            assignments,
            filter,
            from,
        } => {
            let table = db.table(name, path)?;
            for (col, e) in assignments {
                let ty = table.column_index(col).map(|i| table.columns[i].ty);
                inf.walk(e, Some(table), ty);
            }
            match from {
                None => {
                    if let Some(f) = filter {
                        inf.walk(f, Some(table), Some(DataType::Bool));
                    }
                }
                Some(origin) => {
                    // Com FROM, a condição e a fonte andam como num SELECT com JOIN: o SELECT
                    // sintético traz a mesma forma estática das derivadas.
                    let sel = crate::exec::select_of_update(name, &[], filter.as_ref(), origin);
                    let sel_stmt = Statement::Select(Box::new(sel));
                    let estimate = derived::static_value(&sel_stmt, db, session)?;
                    let shape = estimate.as_ref().map_or(&sel_stmt, |e| &e.stmt);
                    let empty = BTreeMap::new();
                    let table_list = estimate.as_ref().map_or(&empty, |e| &e.tables);
                    let search_source = |n: &TableName| derived::search(db, table_list, session, n);
                    if let Statement::Select(s) = shape {
                        infer_select(&mut inf, s, &search_source, session)?;
                    }
                    if let Some(e) = &estimate {
                        inf.subs.extend(e.extras.iter().cloned());
                    }
                }
            }
        }
        Statement::Delete {
            table: name,
            filter,
        } => {
            let table = db.table(name, path)?;
            if let Some(f) = filter {
                inf.walk(f, Some(table), Some(DataType::Bool));
            }
        }
        Statement::SetConfig { name, value, local } => {
            inf.walk(name, None, Some(DataType::Text));
            inf.walk(value, None, Some(DataType::Text));
            inf.walk(local, None, Some(DataType::Bool));
        }
        _ => {}
    }
    if let (Some(items), Some(name)) = (return_value, internal.write_table()) {
        let table = db.table(name, path)?;
        for item in items {
            if let SelectItem::Expr { expr, .. } = item {
                inf.walk(expr, Some(table), None);
            }
        }
    }

    // As consultas das derivadas também têm parâmetros: entram na fila com as de IN.
    if let Some(e) = &static_value {
        inf.subs.extend(e.extras.iter().cloned());
    }
    // Subconsultas achadas durante a inferência, cada uma com a própria tabela.
    while let Some(sub) = inf.subs.pop() {
        infer_select(&mut inf, &sub, &search, session)?;
    }

    let count = inf.max.max(declared.len());
    let mut param_types = Vec::with_capacity(count);
    for n in 1..=count {
        let declared_ty = declared.get(n - 1).copied().flatten();
        let hints = inf.hints.get(&n).map(Vec::as_slice).unwrap_or(&[]);
        let ty = match declared_ty {
            Some(t) => t,
            None => hints.first().copied().unwrap_or(DataType::Text),
        };
        if hints.iter().any(|h| !compatible(*h, ty)) {
            return Err(Error::new(
                sqlstate::INCONSISTENT_TYPES,
                format!("inconsistent types deduced for parameter ${n}"),
            ));
        }
        param_types.push(ty);
    }

    Ok(Prepared { stmt, param_types })
}

/// Substitui os parâmetros pelos valores. Exige a quantidade exata de valores (`08P01`).
pub fn bind(prepared: &Prepared, values: Vec<Value>) -> Result<Statement> {
    let expected = prepared.param_types.len();
    if values.len() != expected {
        return Err(Error::new(
            sqlstate::PROTOCOL_VIOLATION,
            format!(
                "bind message supplies {} parameters, but prepared statement requires {expected}",
                values.len()
            ),
        ));
    }
    let values = values
        .into_iter()
        .zip(&prepared.param_types)
        .map(|(v, ty)| v.coerce_to(*ty))
        .collect::<Result<Vec<_>>>()?;

    let mut stmt = prepared.stmt.clone();
    substitute_stmt(&mut stmt, &values);
    Ok(stmt)
}

/// Dois tipos podem ser o mesmo parâmetro: iguais, ou ambos numéricos.
pub(crate) fn compatible(a: DataType, b: DataType) -> bool {
    let numeric = |t: DataType| {
        matches!(
            t,
            DataType::Int2 | DataType::Int4 | DataType::Int8 | DataType::Float8 | DataType::Numeric
        )
    };
    let date = |t: DataType| matches!(t, DataType::Timestamp | DataType::TimestampTz);
    a == b || (numeric(a) && numeric(b)) || (date(a) && date(b))
}

/// Troca `$n` em todo o comando, incluindo as consultas das derivadas.
fn substitute_stmt(stmt: &mut Statement, values: &[Value]) {
    match stmt {
        Statement::Select(s) => substitute_select(s, values),
        Statement::Update { from, .. } => {
            if let Some(c) = from.as_mut().and_then(|o| o.sub.as_mut()) {
                substitute_query(c, values);
            }
            for_each_expr_mut(stmt, &mut |e| substitute(e, values));
        }
        other => for_each_expr_mut(other, &mut |e| substitute(e, values)),
    }
}

fn substitute_select(s: &mut Select, values: &[Value]) {
    if let Some(c) = &mut s.from_sub {
        substitute_query(c, values);
    }
    for join in &mut s.joins {
        if let Some(c) = &mut join.sub {
            substitute_query(c, values);
        }
    }
    for_each_root_mut(s, &mut |e| substitute(e, values));
}

fn substitute_query(c: &mut Query, values: &[Value]) {
    match c {
        Query::Select(s) => substitute_select(s, values),
        Query::UnionAll(branches) => {
            for s in branches {
                substitute_select(s, values);
            }
        }
    }
}

/// Infere os tipos dos parâmetros de uma consulta `SELECT`. As subconsultas de `IN` são
/// anotadas em `inf.subs` e inferidas depois, cada uma com a própria tabela.
fn infer_select<'a>(
    inf: &mut Inference,
    original: &Select,
    search: &dyn Fn(&TableName) -> Result<Cow<'a, Table>>,
    session: &Session,
) -> Result<()> {
    // Com JOIN, a inferência anda sobre a consulta resolvida (nomes `alias.coluna`).
    let resolved;
    let (s, vista) = if original.joins.is_empty() {
        (original, None)
    } else {
        let (r, join) = crate::join::resolve_query_with(original, search, session)?;
        resolved = r;
        (&resolved, Some(join.vista))
    };
    let origin = match &s.from {
        Some(name) if vista.is_none() => Some(search(name)?),
        _ => None,
    };
    let table = vista.as_ref().or(origin.as_deref());
    if let Some(f) = &s.filter {
        inf.walk(f, table, Some(DataType::Bool));
    }
    for o in &s.order_by {
        inf.walk(&o.expr, table, None);
    }
    for g in &s.group_by {
        inf.walk(g, table, None);
    }
    if let Some(h) = &s.having {
        inf.walk(h, table, Some(DataType::Bool));
    }
    if let Some(Distinct::DistinctOn(exprs)) = &s.distinct {
        for e in exprs {
            inf.walk(e, table, None);
        }
    }
    for item in &s.projection {
        if let SelectItem::Expr { expr, .. } = item {
            inf.walk(expr, table, None);
        }
    }
    if let Some(l) = &s.limit {
        inf.walk(l, table, Some(DataType::Int8));
    }
    if let Some(o) = &s.offset {
        inf.walk(o, table, Some(DataType::Int8));
    }
    for join in &s.joins {
        if let Some(on) = &join.on {
            inf.walk(on, table, Some(DataType::Bool));
        }
    }
    Ok(())
}

#[derive(Default)]
struct Inference {
    hints: BTreeMap<usize, Vec<DataType>>,
    max: usize,
    /// Subconsultas de `IN` ainda não inferidas.
    subs: Vec<Select>,
}

impl Inference {
    /// Percorre uma expressão. `expect` é o tipo que o contexto exige dela, se houver.
    fn walk(&mut self, e: &Expr, table: Option<&Table>, expect: Option<DataType>) {
        match e {
            Expr::Param(n) => {
                self.max = self.max.max(*n);
                if let Some(t) = expect {
                    self.hints.entry(*n).or_default().push(t);
                }
            }
            Expr::Column(_) | Expr::Literal(_) | Expr::Function(_) | Expr::Default => {}
            Expr::Not(x) => self.walk(x, table, Some(DataType::Bool)),
            Expr::And(a, b) | Expr::Or(a, b) => {
                self.walk(a, table, Some(DataType::Bool));
                self.walk(b, table, Some(DataType::Bool));
            }
            Expr::Compare { left, right, .. } => {
                let (tl, tr) = (static_type(left, table), static_type(right, table));
                self.walk(left, table, tr);
                self.walk(right, table, tl);
            }
            Expr::Arith { left, right, .. } => {
                // Um parâmetro ganha o tipo do outro lado, como no `=`.
                let t = static_type(left, table)
                    .or_else(|| static_type(right, table))
                    .or(expect);
                self.walk(left, table, t);
                self.walk(right, table, t);
            }
            Expr::IsNull { expr, .. } => self.walk(expr, table, None),
            Expr::Aggregate { arg, .. } => {
                if let Some(a) = arg {
                    self.walk(a, table, None);
                }
            }
            Expr::Like { expr, pattern, .. } => {
                self.walk(expr, table, Some(DataType::Text));
                self.walk(pattern, table, Some(DataType::Text));
            }
            Expr::InSubquery { expr, select, .. } => {
                self.walk(expr, table, None);
                self.subs.push((**select).clone());
            }
            Expr::Cast { expr, ty } => self.walk(expr, table, Some(*ty)),
            Expr::InList { expr, list, .. } => {
                let ty = static_type(expr, table);
                self.walk(expr, table, None);
                for item in list.iter() {
                    self.walk(item, table, ty);
                }
            }
            Expr::Coalesce(args) => {
                for a in args {
                    self.walk(a, table, None);
                }
            }
            Expr::Case { whens, default } => {
                for (c, x) in whens {
                    self.walk(c, table, Some(DataType::Bool));
                    self.walk(x, table, expect);
                }
                if let Some(d) = default {
                    self.walk(d, table, expect);
                }
            }
            // O primeiro argumento de `date_part` e `date_trunc` é a unidade, um texto.
            Expr::Call { args, .. } => {
                for (i, a) in args.iter().enumerate() {
                    self.walk(a, table, (i == 0).then_some(DataType::Text));
                }
            }
        }
    }
}

/// Tipo estático de um lado de comparação, quando ele é conhecido sem executar.
pub(crate) fn static_type(e: &Expr, table: Option<&Table>) -> Option<DataType> {
    match e {
        Expr::Column(name) => table.and_then(|t| t.column_index(name).map(|i| t.columns[i].ty)),
        Expr::Literal(v) => v.data_type(),
        Expr::Cast { ty, .. } => Some(*ty),
        Expr::Arith { left, right, .. } => {
            let (l, r) = (static_type(left, table)?, static_type(right, table)?);
            Some(crate::exec::arith_type(l, r))
        }
        Expr::Call { name, args } => match (&**name, args.get(1)) {
            ("date_part", _) => Some(DataType::Float8),
            ("date_trunc", Some(a)) => static_type(a, table),
            _ => None,
        },
        // Mesmo tipo de resultado que `check_aggregate` dá: `count` é bigint, `sum` de int4 é
        // bigint, e `max`/`min` mantêm o tipo do argumento.
        Expr::Aggregate { func, arg } => match (func, arg) {
            (AggFunc::Count, _) => Some(DataType::Int8),
            (AggFunc::Sum, Some(a)) => match static_type(a, table)? {
                DataType::Int2 | DataType::Int4 => Some(DataType::Int8),
                DataType::Int8 => Some(DataType::Numeric),
                DataType::Float8 => Some(DataType::Float8),
                _ => None,
            },
            (AggFunc::Max | AggFunc::Min, Some(a)) => static_type(a, table),
            _ => None,
        },
        _ => None,
    }
}

/// Troca `$n` por `Literal(values[n-1])`, em profundidade.
fn substitute(e: &mut Expr, values: &[Value]) {
    match e {
        Expr::Param(n) => {
            let v = values[*n - 1].clone();
            *e = Expr::Literal(v);
        }
        Expr::Cast { expr, .. } => substitute(expr, values),
        Expr::Column(_) | Expr::Literal(_) | Expr::Function(_) | Expr::Default => {}
        Expr::Not(x) | Expr::IsNull { expr: x, .. } => substitute(x, values),
        Expr::Aggregate { arg, .. } => {
            if let Some(a) = arg {
                substitute(a, values);
            }
        }
        Expr::Like { expr, pattern, .. } => {
            substitute(expr, values);
            substitute(pattern, values);
        }
        Expr::Coalesce(args) => {
            for a in args {
                substitute(a, values);
            }
        }
        Expr::Case { whens, default } => {
            for (c, x) in whens.iter_mut() {
                substitute(c, values);
                substitute(x, values);
            }
            if let Some(d) = default {
                substitute(d, values);
            }
        }
        Expr::InSubquery { expr, select, .. } => {
            substitute(expr, values);
            substitute_select(select, values);
        }
        Expr::InList { expr, list, .. } => {
            substitute(expr, values);
            for a in list.iter_mut() {
                substitute(a, values);
            }
        }
        Expr::Call { args, .. } => {
            for a in args.iter_mut() {
                substitute(a, values);
            }
        }
        Expr::And(a, b) | Expr::Or(a, b) => {
            substitute(a, values);
            substitute(b, values);
        }
        Expr::Compare { left, right, .. } | Expr::Arith { left, right, .. } => {
            substitute(left, values);
            substitute(right, values);
        }
    }
}
