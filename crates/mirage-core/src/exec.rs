use std::cmp::Ordering;

use crate::catalog::{Column, Database, Table};
use crate::error::{Error, Result, sqlstate};
use crate::plan::{CmpOp, ColumnMeta, Expr, OrderBy, QueryResult, Select, SelectItem, Statement};
use crate::types::{DataType, Value};

/// Executa um comando sobre o banco.
pub fn execute(db: &mut Database, stmt: Statement) -> Result<QueryResult> {
    match stmt {
        Statement::CreateSchema {
            name,
            if_not_exists,
        } => {
            db.create_schema(&name, if_not_exists)?;
            Ok(command("CREATE SCHEMA"))
        }
        Statement::DropSchema {
            name,
            if_exists,
            cascade,
        } => {
            db.drop_schema(&name, if_exists, cascade)?;
            Ok(command("DROP SCHEMA"))
        }
        Statement::SetSearchPath(path) => {
            db.set_search_path(path);
            Ok(command("SET"))
        }
        Statement::CreateTable {
            name,
            columns,
            if_not_exists,
        } => {
            check_duplicate_columns(&columns)?;
            db.create_table(&name, columns, if_not_exists)?;
            Ok(command("CREATE TABLE"))
        }
        Statement::Insert {
            table,
            columns,
            rows,
        } => {
            let n = insert(db, &table, columns.as_deref(), rows)?;
            Ok(command(&format!("INSERT 0 {n}")))
        }
        Statement::Select(select) => select_rows(db, &select),
    }
}

fn command(tag: &str) -> QueryResult {
    QueryResult {
        columns: Vec::new(),
        rows: Vec::new(),
        command_tag: tag.to_owned(),
    }
}

fn check_duplicate_columns(columns: &[Column]) -> Result<()> {
    for (i, c) in columns.iter().enumerate() {
        if columns[..i].iter().any(|prev| prev.name == c.name) {
            return Err(Error::new(
                sqlstate::DUPLICATE_COLUMN,
                format!("column \"{}\" specified more than once", c.name),
            ));
        }
    }
    Ok(())
}

fn insert(
    db: &mut Database,
    table_name: &crate::catalog::TableName,
    columns: Option<&[String]>,
    rows: Vec<Vec<Value>>,
) -> Result<usize> {
    // Valida tudo antes de escrever: se uma linha falha, nenhuma é inserida.
    let built = {
        let table = db.table(table_name)?;
        let targets = insert_targets(table, columns, &rows)?;
        rows.into_iter()
            .map(|values| build_row(table, &targets, values))
            .collect::<Result<Vec<_>>>()?
    };
    let n = built.len();
    db.table_mut(table_name)?.rows_mut().extend(built);
    Ok(n)
}

/// Para cada valor da linha de entrada, o índice da coluna da tabela que ele preenche.
fn insert_targets(
    table: &Table,
    columns: Option<&[String]>,
    rows: &[Vec<Value>],
) -> Result<Vec<usize>> {
    let targets: Vec<usize> = match columns {
        None => (0..table.columns.len()).collect(),
        Some(names) => names
            .iter()
            .map(|n| {
                table.column_index(n).ok_or_else(|| {
                    Error::new(
                        sqlstate::UNDEFINED_COLUMN,
                        format!(
                            "column \"{n}\" of relation \"{}\" does not exist",
                            table.name
                        ),
                    )
                })
            })
            .collect::<Result<_>>()?,
    };
    for row in rows {
        match row.len().cmp(&targets.len()) {
            Ordering::Less => {
                return Err(Error::new(
                    sqlstate::SYNTAX_ERROR,
                    "INSERT has more target columns than expressions",
                ));
            }
            Ordering::Greater => {
                return Err(Error::new(
                    sqlstate::SYNTAX_ERROR,
                    "INSERT has more expressions than target columns",
                ));
            }
            Ordering::Equal => {}
        }
    }
    Ok(targets)
}

fn build_row(table: &Table, targets: &[usize], values: Vec<Value>) -> Result<Vec<Value>> {
    let mut row = vec![Value::Null; table.columns.len()];
    for (target, value) in targets.iter().zip(values) {
        row[*target] = value;
    }
    for (col, value) in table.columns.iter().zip(row.iter_mut()) {
        if value.is_null() {
            if col.not_null {
                return Err(Error::new(
                    sqlstate::NOT_NULL_VIOLATION,
                    format!(
                        "null value in column \"{}\" of relation \"{}\" violates not-null constraint",
                        col.name, table.name
                    ),
                ));
            }
        } else {
            let v = std::mem::replace(value, Value::Null);
            *value = v.coerce_to(col.ty)?;
        }
    }
    Ok(row)
}

fn select_rows(db: &Database, select: &Select) -> Result<QueryResult> {
    let table = match &select.from {
        Some(name) => Some(db.table(name)?),
        None => None,
    };
    // Sem FROM, a consulta age sobre uma única linha vazia (como `SELECT 1`).
    let unit_row: Vec<Vec<Value>> = vec![Vec::new()];
    let source: &[Vec<Value>] = match table {
        Some(t) => t.rows(),
        None => &unit_row,
    };
    let empty_cols: &[Column] = &[];
    let cols = table.map_or(empty_cols, |t| t.columns.as_slice());

    // 1. Filtro (WHERE): só entra a linha cuja condição é verdadeira.
    let mut selected: Vec<&Vec<Value>> = Vec::new();
    for row in source {
        let keep = match &select.filter {
            None => true,
            Some(f) => passes(&eval(f, row, cols)?),
        };
        if keep {
            selected.push(row);
        }
    }

    // 2. Ordenação (ORDER BY). A sort é estável: empates mantêm a ordem de inserção.
    if !select.order_by.is_empty() {
        let mut keyed: Vec<(Vec<Value>, &Vec<Value>)> = Vec::with_capacity(selected.len());
        for row in &selected {
            let keys = select
                .order_by
                .iter()
                .map(|o| eval(&o.expr, row, cols))
                .collect::<Result<Vec<_>>>()?;
            keyed.push((keys, row));
        }
        let mut failure = None;
        keyed.sort_by(|(a, _), (b, _)| compare_keys(a, b, &select.order_by, &mut failure));
        if let Some(err) = failure {
            return Err(err);
        }
        selected = keyed.into_iter().map(|(_, row)| row).collect();
    }

    // 3. OFFSET e LIMIT.
    let offset = usize::try_from(select.offset.unwrap_or(0)).unwrap_or(usize::MAX);
    let limit = select
        .limit
        .map_or(usize::MAX, |l| usize::try_from(l).unwrap_or(usize::MAX));
    let window = selected.into_iter().skip(offset).take(limit);

    // 4. Projeção.
    let (metas, exprs) = projection(select, table)?;
    let mut rows = Vec::new();
    for row in window {
        let mut out = Vec::with_capacity(exprs.len());
        for e in &exprs {
            out.push(eval(e, row, cols)?);
        }
        rows.push(out);
    }

    let n = rows.len();
    Ok(QueryResult {
        columns: metas,
        rows,
        command_tag: format!("SELECT {n}"),
    })
}

/// Resolve a lista de projeção em metadados de colunas e expressões a avaliar.
fn projection(select: &Select, table: Option<&Table>) -> Result<(Vec<ColumnMeta>, Vec<Expr>)> {
    let mut metas = Vec::new();
    let mut exprs = Vec::new();
    for item in &select.projection {
        match item {
            SelectItem::Wildcard => {
                let t = table.ok_or_else(|| {
                    Error::new(
                        sqlstate::SYNTAX_ERROR,
                        "SELECT * with no tables specified is not valid",
                    )
                })?;
                for c in &t.columns {
                    metas.push(ColumnMeta {
                        name: c.name.clone(),
                        ty: c.ty,
                    });
                    exprs.push(Expr::Column(c.name.clone()));
                }
            }
            SelectItem::Expr { expr, alias } => {
                let name = match (alias, expr) {
                    (Some(a), _) => a.clone(),
                    (None, Expr::Column(c)) => c.clone(),
                    (None, _) => "?column?".to_owned(),
                };
                metas.push(ColumnMeta {
                    name,
                    ty: infer_type(expr, table)?,
                });
                exprs.push(expr.clone());
            }
        }
    }
    Ok((metas, exprs))
}

fn infer_type(expr: &Expr, table: Option<&Table>) -> Result<DataType> {
    Ok(match expr {
        Expr::Column(name) => column(name, table)?.ty,
        Expr::Literal(v) => v.data_type().unwrap_or(DataType::Text),
        Expr::Not(_)
        | Expr::And(..)
        | Expr::Or(..)
        | Expr::Compare { .. }
        | Expr::IsNull { .. } => DataType::Bool,
    })
}

fn column<'a>(name: &str, table: Option<&'a Table>) -> Result<&'a Column> {
    table
        .and_then(|t| t.column_index(name).map(|i| &t.columns[i]))
        .ok_or_else(|| {
            Error::new(
                sqlstate::UNDEFINED_COLUMN,
                format!("column \"{name}\" does not exist"),
            )
        })
}

/// Compara duas listas de chaves de ordenação. `NULL` é tratado como o maior valor,
/// igual ao Postgres: vem por último em `ASC` e primeiro em `DESC`.
fn compare_keys(
    a: &[Value],
    b: &[Value],
    order: &[OrderBy],
    failure: &mut Option<Error>,
) -> Ordering {
    for ((x, y), o) in a.iter().zip(b).zip(order) {
        let ord = match (x.is_null(), y.is_null()) {
            (true, true) => Ordering::Equal,
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            (false, false) => match x.sql_cmp(y) {
                Ok(Some(ord)) => ord,
                Ok(None) => Ordering::Equal,
                Err(e) => {
                    failure.get_or_insert(e);
                    Ordering::Equal
                }
            },
        };
        let ord = if o.desc { ord.reverse() } else { ord };
        if ord != Ordering::Equal {
            return ord;
        }
    }
    Ordering::Equal
}

/// Avalia uma expressão sobre uma linha. Segue a lógica de três valores do SQL.
fn eval(expr: &Expr, row: &[Value], cols: &[Column]) -> Result<Value> {
    Ok(match expr {
        Expr::Column(name) => {
            let idx = cols.iter().position(|c| &c.name == name).ok_or_else(|| {
                Error::new(
                    sqlstate::UNDEFINED_COLUMN,
                    format!("column \"{name}\" does not exist"),
                )
            })?;
            row[idx].clone()
        }
        Expr::Literal(v) => v.clone(),
        Expr::Not(e) => match truth(&eval(e, row, cols)?) {
            Some(b) => Value::Bool(!b),
            None => Value::Null,
        },
        Expr::And(a, b) => {
            let (x, y) = (eval(a, row, cols)?, eval(b, row, cols)?);
            match (truth(&x), truth(&y)) {
                (Some(false), _) | (_, Some(false)) => Value::Bool(false),
                (Some(true), Some(true)) => Value::Bool(true),
                _ => Value::Null,
            }
        }
        Expr::Or(a, b) => {
            let (x, y) = (eval(a, row, cols)?, eval(b, row, cols)?);
            match (truth(&x), truth(&y)) {
                (Some(true), _) | (_, Some(true)) => Value::Bool(true),
                (Some(false), Some(false)) => Value::Bool(false),
                _ => Value::Null,
            }
        }
        Expr::Compare { op, left, right } => {
            let (x, y) = (eval(left, row, cols)?, eval(right, row, cols)?);
            match x.sql_cmp(&y)? {
                None => Value::Null,
                Some(ord) => Value::Bool(match op {
                    CmpOp::Eq => ord == Ordering::Equal,
                    CmpOp::NotEq => ord != Ordering::Equal,
                    CmpOp::Lt => ord == Ordering::Less,
                    CmpOp::LtEq => ord != Ordering::Greater,
                    CmpOp::Gt => ord == Ordering::Greater,
                    CmpOp::GtEq => ord != Ordering::Less,
                }),
            }
        }
        Expr::IsNull { expr, negated } => {
            let is_null = eval(expr, row, cols)?.is_null();
            Value::Bool(is_null != *negated)
        }
    })
}

/// Valor booleano de um resultado: `None` para `NULL`.
fn truth(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        _ => None,
    }
}

/// Só `true` passa no `WHERE`; `false` e `NULL` são descartados.
fn passes(v: &Value) -> bool {
    matches!(v, Value::Bool(true))
}
