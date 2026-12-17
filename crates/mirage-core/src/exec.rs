use std::cmp::Ordering;
use std::collections::HashSet;

use crate::catalog::{
    Column, ColumnDefault, Database, ForeignKey, Table, TableName, constraint_violation, now_for,
    same_key, violation_insert,
};
use crate::derived;
use crate::error::{Error, Result, sqlstate};
use crate::group;
use crate::index::{IndexKey, Probe};
use crate::join;
use crate::plan::{
    AggFunc, ArithOp, CmpOp, ColumnMeta, ConflictAction, Distinct, Expr, FkAction, Join, JoinKind,
    OnConflict, OrderBy, QueryResult, Select, SelectItem, Statement, for_each_expr_mut,
    for_each_root_mut, visit_mut,
};
use crate::session::{SERVER_VERSION, Session, Transaction};
use crate::types::{DataType, Value};

/// Executa um comando sobre o banco, no contexto da sessão.
/// Executa um comando na sessão. Fora de transação, escreve direto no banco compartilhado.
/// Dentro de uma transação (`BEGIN` ... `COMMIT`), roda sobre a cópia da transação.
pub fn execute(db: &mut Database, session: &mut Session, stmt: Statement) -> Result<QueryResult> {
    session.set_instant(crate::datetime::agora());
    match stmt {
        Statement::Begin => return Ok(begin(db, session)),
        Statement::Commit => return commit(db, session),
        Statement::Rollback => {
            session.take_transaction();
            return Ok(command("ROLLBACK"));
        }
        _ => {}
    }
    if let Some(mut tx) = session.take_transaction() {
        if tx.failed {
            session.put_transaction(tx);
            return Err(Error::new(
                sqlstate::IN_FAILED_SQL_TRANSACTION,
                "current transaction is aborted, commands ignored until end of transaction block",
            ));
        }
        let result = run(&mut tx.db, session, stmt);
        if result.is_err() {
            tx.failed = true;
        }
        session.put_transaction(tx);
        return result;
    }
    let writes = writes(&stmt);
    let result = run(db, session, stmt);
    if writes && result.is_ok() {
        let v = db.version() + 1;
        db.set_version(v);
    }
    result
}

/// Comandos que alteram o banco (DDL ou DML).
fn writes(stmt: &Statement) -> bool {
    match stmt {
        Statement::Insert { .. }
        | Statement::Update { .. }
        | Statement::Delete { .. }
        | Statement::CreateTable { .. }
        | Statement::CreateSchema { .. }
        | Statement::DropSchema { .. }
        | Statement::DropTable { .. }
        | Statement::AlterTable { .. }
        | Statement::CreateIndex { .. }
        | Statement::DropIndex { .. } => true,
        Statement::Returning { stmt, .. } => writes(stmt),
        _ => false,
    }
}

/// `BEGIN`: tira a cópia do banco. Dentro de transação, só devolve a tag (como o Postgres,
/// que apenas avisa).
fn begin(db: &Database, session: &mut Session) -> QueryResult {
    if !session.in_transaction() {
        session.put_transaction(Transaction {
            db: db.clone(),
            base_version: db.version(),
            failed: false,
        });
    }
    command("BEGIN")
}

/// `COMMIT`: troca o banco compartilhado pela cópia, se ninguém escreveu desde o `BEGIN`.
/// Numa transação abortada, o resultado é `ROLLBACK`, como no Postgres. Sem transação, `COMMIT`.
fn commit(db: &mut Database, session: &mut Session) -> Result<QueryResult> {
    let Some(tx) = session.take_transaction() else {
        return Ok(command("COMMIT"));
    };
    if tx.failed {
        return Ok(command("ROLLBACK"));
    }
    if db.version() != tx.base_version {
        return Err(Error::new(
            sqlstate::SERIALIZATION_FAILURE,
            "could not serialize access due to concurrent update",
        ));
    }
    let mut new_item = tx.db;
    new_item.set_version(db.version() + 1);
    *db = new_item;
    Ok(command("COMMIT"))
}

/// Executa um comando sobre `db` (o banco da transação, ou o compartilhado). As tabelas
/// derivadas do comando somem ao fim dele.
fn run(db: &mut Database, session: &mut Session, stmt: Statement) -> Result<QueryResult> {
    let result = run_statement(db, session, stmt);
    db.clear_derived();
    result
}

/// Materializa as derivadas e executa o comando. Sem limpar o registro: as derivadas também
/// passam por aqui, e o comando de fora ainda precisa das tabelas que já foram calculadas.
pub(crate) fn run_statement(
    db: &mut Database,
    session: &mut Session,
    mut stmt: Statement,
) -> Result<QueryResult> {
    derived::materialize_stmt(&mut stmt, db, session)?;
    let stmt = prepare_fn(stmt, db, session)?;
    match stmt {
        Statement::SetGuc { name, value } => {
            session.set_guc(&name, &value)?;
            Ok(command("SET"))
        }
        Statement::SetConfig { name, value, local } => {
            let name = match eval(&name, &[], &[])? {
                Value::Text(s) => s,
                _ => {
                    return Err(Error::new(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "set_config: o nome do parâmetro não pode ser nulo",
                    ));
                }
            };
            let value = eval(&value, &[], &[])?.to_text().unwrap_or_default();
            // `local` vem como booleano; NULL conta como falso. Ainda não é desfeito no fim da transação.
            let _local = matches!(eval(&local, &[], &[])?, Value::Bool(true));
            session.set_guc(&name, &value)?;
            // Devolve o valor como ficou guardado (o fuso vira o nome canônico).
            let new_item = session.guc(&name)?;
            Ok(QueryResult {
                columns: vec![ColumnMeta {
                    name: "set_config".to_owned(),
                    ty: DataType::Text,
                }],
                rows: vec![vec![Value::Text(new_item)]],
                command_tag: "SELECT 1".to_owned(),
            })
        }
        Statement::Show(name) => {
            let value = session.guc(&name)?;
            Ok(QueryResult {
                columns: vec![ColumnMeta {
                    name: name.clone(),
                    ty: DataType::Text,
                }],
                rows: vec![vec![Value::Text(value)]],
                command_tag: "SHOW".to_owned(),
            })
        }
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
        Statement::AlterTable { table, ops } => {
            db.alter_table(&table, session.search_path(), ops, session.instant())?;
            Ok(command("ALTER TABLE"))
        }
        Statement::DropTable {
            names,
            if_exists,
            cascade,
        } => {
            db.drop_tables(&names, session.search_path(), if_exists, cascade)?;
            Ok(command("DROP TABLE"))
        }
        Statement::SetSearchPath(path) => {
            session.set_search_path(path);
            Ok(command("SET"))
        }
        Statement::CreateTable {
            name,
            columns,
            uniques,
            fks,
            if_not_exists,
        } => {
            check_duplicate_columns(&columns)?;
            db.create_table(
                &name,
                columns,
                &uniques,
                &fks,
                if_not_exists,
                session.search_path(),
            )?;
            Ok(command("CREATE TABLE"))
        }
        Statement::CreateIndex {
            name,
            table,
            columns,
            unique,
            if_not_exists,
            predicate,
        } => {
            if let Some(p) = &predicate {
                let t = db.table(&table, session.search_path())?;
                if any_node(p, &|e| matches!(e, Expr::Aggregate { .. })) {
                    return Err(Error::new(
                        sqlstate::GROUPING_ERROR,
                        "aggregate functions are not allowed in index predicate",
                    ));
                }
                expect_boolean(check_expr(p, Some(t))?, "WHERE")?;
            }
            db.create_index(
                &table,
                session.search_path(),
                name,
                &columns,
                unique,
                if_not_exists,
                predicate.map(|p| *p),
            )?;
            Ok(command("CREATE INDEX"))
        }
        Statement::DropIndex { names, if_exists } => {
            db.drop_indexes(&names, session.search_path(), if_exists)?;
            Ok(command("DROP INDEX"))
        }
        Statement::Insert {
            table,
            columns,
            rows,
            on_conflict,
        } => {
            let (n, _) = insert(
                db,
                session,
                &table,
                columns.as_deref(),
                rows,
                on_conflict.as_ref(),
                false,
            )?;
            Ok(command(&format!("INSERT 0 {n}")))
        }
        Statement::Select(select) => select_rows(db, session, &select),
        Statement::Delete { table, filter } => {
            let (n, _) = delete(db, session, &table, filter.as_ref(), false)?;
            Ok(command(&format!("DELETE {n}")))
        }
        Statement::Returning { stmt, items } => returning(db, session, *stmt, &items),
        Statement::Update {
            table,
            assignments,
            filter,
            from,
        } => {
            let (n, _) = update(
                db,
                session,
                &table,
                &assignments,
                filter.as_ref(),
                from.as_deref(),
                false,
            )?;
            Ok(command(&format!("UPDATE {n}")))
        }
        Statement::Begin | Statement::Commit | Statement::Rollback => {
            unreachable!("comandos de controle são tratados em execute")
        }
    }
}

/// Troca as funções de sistema pelo valor que têm na sessão. Antes disso, a
/// coluna de uma função sem alias ganha o nome da função, como no Postgres.
fn resolve_functions(mut stmt: Statement, db: &Database, session: &Session) -> Result<Statement> {
    if let Statement::Select(s) = &mut stmt {
        for item in &mut s.projection {
            if let SelectItem::Expr {
                expr: Expr::Function(name),
                alias,
            } = item
                && alias.is_none()
            {
                *alias = Some(name.clone());
            }
        }
    }
    let mut failure = None;
    for_each_expr_mut(&mut stmt, &mut |top| {
        visit_mut(top, &mut |node| {
            if let Expr::Function(name) = node {
                match session_function(name, db, session) {
                    Ok(v) => *node = Expr::Literal(v),
                    Err(e) => {
                        failure.get_or_insert(e);
                    }
                }
            }
        });
    });
    if let Some(e) = failure {
        return Err(e);
    }
    // Depois das funções: `now()` já virou literal de data quando a comparação é checada.
    coerce_text_literals(&mut stmt, db, session)?;
    Ok(stmt)
}

/// Valor das funções de sistema suportadas. Qualquer outra gera `42883`.
fn session_function(name: &str, db: &Database, session: &Session) -> Result<Value> {
    match name {
        "version" => Ok(Value::Text(format!(
            "PostgreSQL {SERVER_VERSION} (mirage {}) on x86_64-pc-linux-gnu, 64-bit",
            env!("CARGO_PKG_VERSION")
        ))),
        "current_schema" => Ok(session
            .search_path()
            .iter()
            .find(|s| db.schema(s).is_some())
            .map_or(Value::Null, |s| Value::Text(s.clone()))),
        "current_database" => Ok(Value::Text(session.database().to_owned())),
        "now" | "current_timestamp" => Ok(Value::TimestampTz(session.instant())),
        other => Err(undefined_function(other)),
    }
}

fn undefined_function(name: &str) -> Error {
    Error::new(
        sqlstate::UNDEFINED_FUNCTION,
        format!("function {name}() does not exist"),
    )
}

/// Metadados das colunas de um comando, sem executá-lo e sem ler linhas.
/// Comandos sem linhas devolvem vazio. Erros de coluna e de tipo aparecem aqui,
/// como no `Describe` do Postgres.
pub fn describe(db: &Database, session: &Session, stmt: &Statement) -> Result<Vec<ColumnMeta>> {
    let db = session.visible(db);
    // Com derivada, as colunas vêm da forma estática: nada é executado, então o `$n` ainda sem
    // valor não atrapalha.
    if let Some(shape) = derived::static_value(stmt, db, session)?
        && let Statement::Select(s) = &shape.stmt
    {
        return derived::goals_of(s, &shape.tables, db, session);
    }
    match stmt {
        Statement::Select(select) if !select.joins.is_empty() => {
            let (resolved, join) = join::resolve_query(select, db, session)?;
            check_select(&resolved, Some(&join.vista))?;
            Ok(projection(&resolved, Some(&join.vista))?.0)
        }
        Statement::Select(select) => {
            let origin = match &select.from {
                Some(name) => {
                    Some(db.table_to_read(name, session.search_path(), session.database())?)
                }
                None => None,
            };
            let table = origin.as_deref();
            check_select(select, table)?;
            Ok(projection(select, table)?.0)
        }
        Statement::Show(name) => Ok(vec![ColumnMeta {
            name: name.clone(),
            ty: DataType::Text,
        }]),
        Statement::SetConfig { .. } => Ok(vec![ColumnMeta {
            name: "set_config".to_owned(),
            ty: DataType::Text,
        }]),
        Statement::Update {
            table,
            assignments,
            filter,
            from,
        } => {
            // Com FROM, a checagem depende da fonte: fica para a execução.
            if from.is_none() {
                let t = db.table(table, session.search_path())?;
                check_update(t, assignments, filter.as_ref())?;
            }
            Ok(Vec::new())
        }
        Statement::Delete { table, filter } => {
            let t = db.table(table, session.search_path())?;
            check_delete(t, filter.as_ref())?;
            Ok(Vec::new())
        }
        Statement::Returning { stmt, items } => {
            describe(db, session, stmt)?;
            let name = stmt.write_table().ok_or_else(without_write_table)?;
            let t = db.table(name, session.search_path())?;
            Ok(projection_of(items, Some(t))?.0)
        }
        _ => Ok(Vec::new()),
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

/// INSERT. Devolve quantas linhas entraram e, se `returning`, as próprias linhas (para RETURNING).
/// Avalia as expressões de cada linha antes de qualquer escrita. `None` marca `DEFAULT`: o valor
/// da coluna sai do padrão, se houver.
fn evaluate_rows(rows: &[Vec<Expr>]) -> Result<Vec<Vec<Option<Value>>>> {
    rows.iter()
        .map(|row| {
            row.iter()
                .map(|e| match e {
                    Expr::Default => Ok(None),
                    other => eval(other, &[], &[]).map(Some),
                })
                .collect::<Result<Vec<Option<Value>>>>()
        })
        .collect()
}

/// Dados de um INSERT com `ON CONFLICT`, resolvidos uma vez antes da primeira linha.
struct ConflictContext {
    targets: Vec<usize>,
    /// Colunas do árbitro; `None` quando não há alvo (só com `DO NOTHING`).
    arbiter: Option<Vec<usize>>,
    do_nothing: bool,
    sets: Vec<(usize, Expr)>,
    columns: Vec<Column>,
    /// Colunas da tabela seguidas das `excluded.<coluna>`, para avaliar o `SET`.
    combined_rows: Vec<Column>,
    table_name: String,
    child_key: (String, String),
    referencing: Vec<(String, String, ForeignKey)>,
}

fn insert(
    db: &mut Database,
    session: &Session,
    table_name: &TableName,
    columns: Option<&[String]>,
    rows: Vec<Vec<Expr>>,
    conflict: Option<&OnConflict>,
    return_value: bool,
) -> Result<(usize, Vec<Vec<Value>>)> {
    let path = session.search_path();
    let rows = evaluate_rows(&rows)?;
    if let Some(conflict) = conflict {
        return insert_with_conflict(
            db,
            session,
            table_name,
            columns,
            rows,
            conflict,
            return_value,
        );
    }

    let table = db.table(table_name, path)?;
    let child_key = db.locate(table_name, path)?;
    let targets = insert_targets(table, columns, &rows)?;
    // Como no Postgres, o contador de `serial` avança mesmo quando o INSERT falha.
    let mut serials: Vec<Option<i64>> = table.columns.iter().map(|c| c.serial_next).collect();
    let mut built: Vec<Vec<Value>> = Vec::with_capacity(rows.len());
    // Chaves já aceitas neste mesmo comando, ainda fora do índice.
    let mut pending: HashSet<IndexKey> = HashSet::new();
    // Chaves únicas já aceitas neste comando, uma coleção por índice único.
    let mut pending_unique: Vec<HashSet<Vec<IndexKey>>> =
        vec![HashSet::new(); table.indexes().iter().filter(|i| i.unique).count()];
    let mut failure = None;
    for values in rows {
        match build_row(table, &targets, values, &mut serials, session.instant()) {
            Ok(row) => match check_primary_key(table, &pending, &row) {
                Ok(key) => match check_unique_indexes(table, &pending_unique, &row) {
                    Ok(keys) => {
                        if let Err(e) =
                            check_fks_row(db, table, (&child_key.0, &child_key.1), &row, &built)
                        {
                            failure = Some(e);
                            break;
                        }
                        pending.extend(key);
                        for (set, key) in pending_unique.iter_mut().zip(keys) {
                            set.extend(key);
                        }
                        built.push(row);
                    }
                    Err(e) => {
                        failure = Some(e);
                        break;
                    }
                },
                Err(e) => {
                    failure = Some(e);
                    break;
                }
            },
            Err(e) => {
                failure = Some(e);
                break;
            }
        }
    }
    let target = db.table_mut(table_name, path)?;
    for (col, next) in target.columns.iter_mut().zip(serials) {
        col.serial_next = next;
    }
    if let Some(e) = failure {
        return Err(e);
    }
    let n = built.len();
    let rows = if return_value {
        built.clone()
    } else {
        Vec::new()
    };
    target.append(built);
    Ok((n, rows))
}

/// INSERT com `ON CONFLICT`. Aplica linha a linha sobre a própria tabela, como o Postgres. Se
/// qualquer linha falha, a tabela volta ao estado anterior; o contador de `serial` não volta.
fn insert_with_conflict(
    db: &mut Database,
    session: &Session,
    table_name: &TableName,
    columns: Option<&[String]>,
    rows: Vec<Vec<Option<Value>>>,
    conflict: &OnConflict,
    return_value: bool,
) -> Result<(usize, Vec<Vec<Value>>)> {
    let path = session.search_path();
    let ctx = {
        let table = db.table(table_name, path)?;
        let targets = insert_targets(table, columns, &rows)?;
        let (arbiter, do_nothing, sets) = match (&conflict.target, &conflict.action) {
            (None, ConflictAction::DoUpdate(_)) => {
                return Err(Error::new(
                    sqlstate::SYNTAX_ERROR,
                    "ON CONFLICT DO UPDATE requer um alvo de conflito",
                ));
            }
            (None, ConflictAction::DoNothing) => (None, true, Vec::new()),
            (Some(names), fk_action) => {
                let idx = columns_of_target(table, names)?;
                let sets = match fk_action {
                    ConflictAction::DoNothing => Vec::new(),
                    ConflictAction::DoUpdate(assignments) => assignments
                        .iter()
                        .map(|(c, e)| resolve_set(table, c, e))
                        .collect::<Result<Vec<_>>>()?,
                };
                (
                    Some(idx),
                    matches!(fk_action, ConflictAction::DoNothing),
                    sets,
                )
            }
        };
        let child_key = db.locate(table_name, path)?;
        let referencing = db.foreign_keys_to(&child_key.0, &child_key.1);
        ConflictContext {
            targets,
            arbiter,
            do_nothing,
            sets,
            columns: table.columns.clone(),
            combined_rows: combined_columns(&table.columns),
            table_name: table.name.clone(),
            child_key,
            referencing,
        }
    };
    let original = db.table(table_name, path)?.clone();
    let mut serials: Vec<Option<i64>> = original.columns.iter().map(|c| c.serial_next).collect();
    let result = apply_with_conflict(
        db,
        table_name,
        path,
        &ctx,
        rows,
        &mut serials,
        session.instant(),
        return_value,
    );
    let target = db.table_mut(table_name, path)?;
    if result.is_err() {
        *target = original;
    }
    for (col, next) in target.columns.iter_mut().zip(serials) {
        col.serial_next = next;
    }
    result
}

#[allow(clippy::too_many_arguments)]
fn apply_with_conflict(
    db: &mut Database,
    table_name: &TableName,
    path: &[String],
    ctx: &ConflictContext,
    rows: Vec<Vec<Option<Value>>>,
    serials: &mut [Option<i64>],
    instant: i64,
    return_value: bool,
) -> Result<(usize, Vec<Vec<Value>>)> {
    let key = (ctx.child_key.0.as_str(), ctx.child_key.1.as_str());
    let mut n = 0;
    let mut affected = Vec::new();
    // Posições já inseridas ou atualizadas neste comando: tocar de novo é erro (`21000`).
    let mut touched: HashSet<usize> = HashSet::new();
    for values in rows {
        let row = build_row(
            db.table(table_name, path)?,
            &ctx.targets,
            values,
            serials,
            instant,
        )?;
        let table = db.table(table_name, path)?;
        let existing = match &ctx.arbiter {
            Some(cols) => {
                let v: Vec<Value> = cols.iter().map(|&c| row[c].clone()).collect();
                if v.iter().any(Value::is_null) {
                    None
                } else {
                    table.position_of(cols, &v)
                }
            }
            None => table.any_position(&row),
        };
        match existing {
            None => {
                check_fks_row(db, table, key, &row, &[])?;
                check_primary_key(table, &HashSet::new(), &row)?;
                let empty =
                    vec![HashSet::new(); table.indexes().iter().filter(|i| i.unique).count()];
                check_unique_indexes(table, &empty, &row)?;
                let pos = table.rows().len();
                db.table_mut(table_name, path)?.append(vec![row.clone()]);
                touched.insert(pos);
                n += 1;
                if return_value {
                    affected.push(row);
                }
            }
            Some(_) if ctx.do_nothing => {}
            Some(pos) => {
                if touched.contains(&pos) {
                    return Err(Error::new(
                        sqlstate::CARDINALITY_VIOLATION,
                        "ON CONFLICT DO UPDATE command cannot affect row a second time",
                    ));
                }
                let old = table.rows()[pos].clone();
                let new_item = new_row(&old, &row, ctx)?;
                let new_rows = vec![(pos, new_item.clone())];
                check_updated_keys(table, &new_rows)?;
                check_updated_unique(table, &new_rows)?;
                check_fks_row(db, table, key, &new_item, &[])?;
                check_parent_key_updated(db, &ctx.referencing, &old, &new_item)?;
                db.table_mut(table_name, path)?.replace(new_rows);
                touched.insert(pos);
                n += 1;
                if return_value {
                    affected.push(new_item);
                }
            }
        }
    }
    Ok((n, affected))
}

/// Linha que o `DO UPDATE SET` produz: as expressões leem a linha existente e a proposta.
fn new_row(old: &[Value], proposed: &[Value], ctx: &ConflictContext) -> Result<Vec<Value>> {
    let mut combined = old.to_vec();
    combined.extend_from_slice(proposed);
    let mut new_item = old.to_vec();
    for (target, e) in &ctx.sets {
        let v = eval(e, &combined, &ctx.combined_rows)?;
        new_item[*target] = assign_value(&ctx.columns[*target], &ctx.table_name, v)?;
    }
    Ok(new_item)
}

fn combined_columns(columns: &[Column]) -> Vec<Column> {
    let mut out = columns.to_vec();
    out.extend(columns.iter().map(|c| {
        let mut deleted = c.clone();
        deleted.name = format!("excluded.{}", c.name);
        deleted
    }));
    out
}

fn resolve_set(table: &Table, column: &str, e: &Expr) -> Result<(usize, Expr)> {
    let i = table.column_index(column).ok_or_else(|| {
        Error::new(
            sqlstate::UNDEFINED_COLUMN,
            format!(
                "column \"{column}\" of relation \"{}\" does not exist",
                table.name
            ),
        )
    })?;
    Ok((i, e.clone()))
}

/// Colunas do alvo de `ON CONFLICT`. Precisa casar com uma chave única, como no Postgres.
fn columns_of_target(table: &Table, names: &[String]) -> Result<Vec<usize>> {
    let idx = names
        .iter()
        .map(|n| {
            table.column_index(n).ok_or_else(|| {
                Error::new(
                    sqlstate::UNDEFINED_COLUMN,
                    format!("column \"{n}\" does not exist"),
                )
            })
        })
        .collect::<Result<Vec<_>>>()?;
    if !table.has_unique(&idx) {
        return Err(Error::new(
            sqlstate::INVALID_COLUMN_REFERENCE,
            "there is no unique or exclusion constraint matching the ON CONFLICT specification",
        ));
    }
    Ok(idx)
}

/// Apaga as linhas que casam com o filtro. Devolve quantas foram apagadas.
/// DELETE. Devolve quantas linhas saíram e, se `returning`, as linhas apagadas.
fn delete(
    db: &mut Database,
    session: &Session,
    table_name: &TableName,
    filter: Option<&Expr>,
    return_value: bool,
) -> Result<(usize, Vec<Vec<Value>>)> {
    let path = session.search_path();
    let table = db.table(table_name, path)?;
    check_delete(table, filter)?;
    let positions = matching_positions(table, filter)?;
    let n = positions.len();
    let rows = if return_value {
        positions.iter().map(|&p| table.rows()[p].clone()).collect()
    } else {
        Vec::new()
    };
    let target = db.locate(table_name, path)?;
    delete_with_fks(db, target, positions)?;
    Ok((n, rows))
}

/// Atualiza as linhas que casam com o filtro. Em duas fases: primeiro calcula e valida tudo
/// sem tocar na tabela; só depois grava. Uma falha no meio não altera nenhuma linha.
/// UPDATE. Devolve quantas linhas mudaram e, se `returning`, as linhas com os valores novos.
fn update(
    db: &mut Database,
    session: &Session,
    table_name: &TableName,
    assignments: &[(String, Expr)],
    filter: Option<&Expr>,
    from: Option<&Join>,
    return_value: bool,
) -> Result<(usize, Vec<Vec<Value>>)> {
    if let Some(origin) = from {
        return update_with_origin(
            db,
            session,
            table_name,
            assignments,
            filter,
            origin,
            return_value,
        );
    }
    let path = session.search_path();
    let table = db.table(table_name, path)?;

    // Checagem estática: colunas, valores e WHERE, antes de ler qualquer linha.
    let targets = check_update(table, assignments, filter)?;

    // Fase 1: calcular as linhas novas. O contador de `serial` avança mesmo se algo falhar,
    // como no INSERT, então ele é gravado de volta nos dois casos.
    let positions = matching_positions(table, filter)?;
    let mut serials: Vec<Option<i64>> = table.columns.iter().map(|c| c.serial_next).collect();
    let new_rows = plan_updates(
        table,
        &targets,
        assignments,
        &positions,
        &mut serials,
        session.instant(),
    );
    let target = db.table_mut(table_name, path)?;
    for (col, next) in target.columns.iter_mut().zip(serials) {
        col.serial_next = next;
    }
    let new_rows = new_rows?;
    apply_new_rows(db, session, table_name, new_rows, return_value)
}

/// `UPDATE ... FROM`. A condição e os SET são resolvidos como num SELECT com JOIN (ver
/// `select_of_update`). Cada linha alvo é combinada com a primeira linha da fonte que casa, e a
/// partir daí o cálculo e as checagens são os do UPDATE simples.
fn update_with_origin(
    db: &mut Database,
    session: &Session,
    table_name: &TableName,
    assignments: &[(String, Expr)],
    filter: Option<&Expr>,
    origin: &Join,
    return_value: bool,
) -> Result<(usize, Vec<Vec<Value>>)> {
    let path = session.search_path();
    let sel = select_of_update(table_name, assignments, filter, origin);
    let (resolved, join) = crate::join::resolve_query(&sel, db, session)?;
    let vista = &join.vista;
    let cols = vista.columns.as_slice();
    let target = db.table(table_name, path)?;
    let targets = targets_of_update(target, assignments)?;
    let exprs: Vec<&Expr> = resolved
        .projection
        .iter()
        .map(|item| match item {
            SelectItem::Expr { expr, .. } => expr,
            _ => unreachable!("UPDATE ... FROM só tem atribuições na projeção"),
        })
        .collect();
    for e in &exprs {
        if !matches!(e, Expr::Default) {
            check_expr(e, Some(vista))?;
        }
    }
    let join = &resolved.joins[0];
    let on = join.on.as_ref();
    if let Some(c) = on {
        check_expr(c, Some(vista))?;
    }
    let source = db.table_to_read(&join.table, path, session.database())?;

    let mut serials: Vec<Option<i64>> = target.columns.iter().map(|c| c.serial_next).collect();
    let instant = session.instant();
    let new_rows = plan_with_origin(
        target,
        &source,
        on,
        cols,
        &targets,
        &exprs,
        &mut serials,
        instant,
    );
    let target = db.table_mut(table_name, path)?;
    for (col, next) in target.columns.iter_mut().zip(serials) {
        col.serial_next = next;
    }
    let new_rows = new_rows?;
    apply_new_rows(db, session, table_name, new_rows, return_value)
}

/// Primeira linha da fonte que casa com a condição, para cada linha alvo. Devolve as linhas novas
/// com a posição de cada uma.
#[allow(clippy::too_many_arguments)]
fn plan_with_origin(
    target: &Table,
    source: &Table,
    on: Option<&Expr>,
    cols: &[Column],
    targets: &[usize],
    exprs: &[&Expr],
    serials: &mut [Option<i64>],
    instant: i64,
) -> Result<Vec<(usize, Vec<Value>)>> {
    let mut new_rows = Vec::new();
    let mut joined: Vec<Value> = Vec::new();
    for (p, old) in target.rows().iter().enumerate() {
        let mut matched = false;
        for dir in source.rows() {
            joined.clear();
            joined.extend_from_slice(old);
            joined.extend_from_slice(dir);
            let ok = match on {
                None => true,
                Some(c) => passes(&eval(c, &joined, cols)?),
            };
            if ok {
                matched = true;
                break;
            }
        }
        if !matched {
            continue;
        }
        let mut new_item = old.clone();
        for (dest, e) in targets.iter().zip(exprs) {
            let col = &target.columns[*dest];
            let v = match e {
                Expr::Default => column_default(col, &mut serials[*dest], instant)?,
                other => eval(other, &joined, cols)?,
            };
            new_item[*dest] = assign_value(col, &target.name, v)?;
        }
        new_rows.push((p, new_item));
    }
    Ok(new_rows)
}

/// SELECT equivalente ao UPDATE ... FROM: a tabela alvo juntada à fonte pela condição, com cada
/// atribuição como item da projeção. Serve para resolver nomes com a mesma regra do JOIN.
pub(crate) fn select_of_update(
    table_name: &TableName,
    assignments: &[(String, Expr)],
    filter: Option<&Expr>,
    origin: &Join,
) -> Select {
    Select {
        from: Some(table_name.clone()),
        from_alias: None,
        from_sub: None,
        joins: vec![Join {
            kind: JoinKind::Inner,
            table: origin.table.clone(),
            alias: origin.alias.clone(),
            on: filter.cloned(),
            sub: origin.sub.clone(),
        }],
        group_by: Vec::new(),
        having: None,
        distinct: None,
        projection: assignments
            .iter()
            .map(|(col, e)| SelectItem::Expr {
                expr: e.clone(),
                alias: Some(col.clone()),
            })
            .collect(),
        filter: None,
        order_by: Vec::new(),
        limit: None,
        offset: None,
    }
}

/// Posição, na tabela, de cada coluna atribuída pelo SET.
fn targets_of_update(table: &Table, assignments: &[(String, Expr)]) -> Result<Vec<usize>> {
    assignments
        .iter()
        .map(|(name, _)| {
            table.column_index(name).ok_or_else(|| {
                Error::new(
                    sqlstate::UNDEFINED_COLUMN,
                    format!(
                        "column \"{name}\" of relation \"{}\" does not exist",
                        table.name
                    ),
                )
            })
        })
        .collect()
}

/// Fase 2 do UPDATE, igual para as duas formas: confere chaves e referências, depois grava.
fn apply_new_rows(
    db: &mut Database,
    session: &Session,
    table_name: &TableName,
    new_rows: Vec<(usize, Vec<Value>)>,
    return_value: bool,
) -> Result<(usize, Vec<Vec<Value>>)> {
    let path = session.search_path();
    // Fase 2: a chave é conferida ao fim do comando. Uma chave nova só conflita com linha que
    // não está sendo atualizada, ou com outra linha atualizada para a mesma chave.
    let target = db.table(table_name, path)?;
    check_updated_keys(target, &new_rows)?;
    check_updated_unique(target, &new_rows)?;
    let child_key = db.locate(table_name, path)?;
    // Quem aponta para esta tabela não muda por linha: calcula uma vez por comando.
    let referencing = db.foreign_keys_to(&child_key.0, &child_key.1);
    for (pos, row) in &new_rows {
        check_fks_row(db, target, (&child_key.0, &child_key.1), row, &[])?;
        check_parent_key_updated(db, &referencing, &target.rows()[*pos], row)?;
    }
    let n = new_rows.len();
    let rows = if return_value {
        new_rows.iter().map(|(_, row)| row.clone()).collect()
    } else {
        Vec::new()
    };
    db.table_mut(table_name, path)?.replace(new_rows);
    Ok((n, rows))
}

/// Calcula as linhas novas. Todas as expressões de SET leem a linha antiga.
fn plan_updates(
    table: &Table,
    targets: &[usize],
    assignments: &[(String, Expr)],
    positions: &[usize],
    serials: &mut [Option<i64>],
    instant: i64,
) -> Result<Vec<(usize, Vec<Value>)>> {
    let cols = table.columns.as_slice();
    let mut new_rows = Vec::with_capacity(positions.len());
    for &p in positions {
        let old = &table.rows()[p];
        let mut new_item = old.clone();
        for (target, (_, e)) in targets.iter().zip(assignments) {
            let col = &table.columns[*target];
            let v = match e {
                Expr::Default => column_default(col, &mut serials[*target], instant)?,
                other => eval(other, old, cols)?,
            };
            new_item[*target] = assign_value(col, &table.name, v)?;
        }
        new_rows.push((p, new_item));
    }
    Ok(new_rows)
}

/// Chave primária depois do UPDATE: duas linhas com a mesma chave nova dão 23505, e uma chave
/// nova que já existe em outra linha, que não está sendo atualizada, também.
fn check_updated_keys(table: &Table, new_rows: &[(usize, Vec<Value>)]) -> Result<()> {
    let Some(col) = table.pk_column() else {
        return Ok(());
    };
    let updated: HashSet<usize> = new_rows.iter().map(|(p, _)| *p).collect();
    let mut keys = HashSet::new();
    for (_, row) in new_rows {
        let Some(key) = IndexKey::stored(&row[col]) else {
            continue;
        };
        let occupied_outside = table.pk_lookup(&key).is_some_and(|q| !updated.contains(&q));
        if occupied_outside || !keys.insert(key) {
            return Err(Error::new(
                sqlstate::UNIQUE_VIOLATION,
                format!(
                    "duplicate key value violates unique constraint \"{}_pkey\"",
                    table.name
                ),
            ));
        }
    }
    Ok(())
}

/// Índices únicos depois do UPDATE: a mesma regra da chave primária, aplicada a cada índice.
fn check_updated_unique(table: &Table, new_rows: &[(usize, Vec<Value>)]) -> Result<()> {
    let updated: HashSet<usize> = new_rows.iter().map(|(p, _)| *p).collect();
    for idx in table.indexes().iter().filter(|i| i.unique) {
        let mut keys = HashSet::new();
        for (_, row) in new_rows {
            let Some(key) = idx.key_of(row) else {
                continue;
            };
            let occupied_outside = idx.holds(&key).is_some_and(|q| !updated.contains(&q));
            if occupied_outside || !keys.insert(key) {
                return Err(unique_violation(&idx.name));
            }
        }
    }
    Ok(())
}

fn unique_violation(name: &str) -> Error {
    Error::new(
        sqlstate::UNIQUE_VIOLATION,
        format!("duplicate key value violates unique constraint \"{name}\""),
    )
}

/// Chaves únicas da linha, uma por índice único (`None` quando a linha tem NULL). Falha se a
/// chave já existe na tabela ou entre as linhas anteriores do mesmo comando (`pending`).
fn check_unique_indexes(
    table: &Table,
    pending: &[HashSet<Vec<IndexKey>>],
    row: &[Value],
) -> Result<Vec<Option<Vec<IndexKey>>>> {
    let mut keys = Vec::with_capacity(pending.len());
    for (idx, pend) in table.indexes().iter().filter(|i| i.unique).zip(pending) {
        let key = idx.key_of(row);
        if let Some(k) = &key
            && (idx.holds(k).is_some() || pend.contains(k))
        {
            return Err(unique_violation(&idx.name));
        }
        keys.push(key);
    }
    Ok(keys)
}

/// Checagem estática de DELETE: o WHERE precisa ser booleano.
fn check_delete(table: &Table, filter: Option<&Expr>) -> Result<()> {
    if let Some(f) = filter {
        expect_boolean(check_expr(f, Some(table))?, "WHERE")?;
    }
    Ok(())
}

/// Checagem estática de UPDATE: colunas do SET, valores e WHERE. Devolve a posição de cada coluna.
fn check_update(
    table: &Table,
    assignments: &[(String, Expr)],
    filter: Option<&Expr>,
) -> Result<Vec<usize>> {
    let targets = targets_of_update(table, assignments)?;
    for (_, e) in assignments {
        if !matches!(e, Expr::Default) {
            check_expr(e, Some(table))?;
        }
    }
    check_delete(table, filter)?;
    Ok(targets)
}

fn without_write_table() -> Error {
    Error::new(
        sqlstate::FEATURE_NOT_SUPPORTED,
        "RETURNING só existe em INSERT, UPDATE e DELETE",
    )
}

/// Comando de escrita com `RETURNING`: executa, e projeta cada linha afetada.
fn returning(
    db: &mut Database,
    session: &Session,
    stmt: Statement,
    items: &[SelectItem],
) -> Result<QueryResult> {
    if items.iter().any(|item| {
        matches!(item, SelectItem::Expr { expr, .. }
            if any_node(expr, &|e| matches!(e, Expr::Aggregate { .. })))
    }) {
        return Err(Error::new(
            sqlstate::GROUPING_ERROR,
            "aggregate functions are not allowed in RETURNING",
        ));
    }
    let name = stmt
        .write_table()
        .cloned()
        .ok_or_else(without_write_table)?;
    let (tag, rows) = match stmt {
        Statement::Insert {
            table,
            columns,
            rows,
            on_conflict,
        } => {
            let (n, l) = insert(
                db,
                session,
                &table,
                columns.as_deref(),
                rows,
                on_conflict.as_ref(),
                true,
            )?;
            (format!("INSERT 0 {n}"), l)
        }
        Statement::Update {
            table,
            assignments,
            filter,
            from,
        } => {
            let (n, l) = update(
                db,
                session,
                &table,
                &assignments,
                filter.as_ref(),
                from.as_deref(),
                true,
            )?;
            (format!("UPDATE {n}"), l)
        }
        Statement::Delete { table, filter } => {
            let (n, l) = delete(db, session, &table, filter.as_ref(), true)?;
            (format!("DELETE {n}"), l)
        }
        _ => return Err(without_write_table()),
    };
    let table = db.table(&name, session.search_path())?;
    let (metas, exprs) = projection_of(items, Some(table))?;
    let mut out_rows = Vec::with_capacity(rows.len());
    for row in &rows {
        let mut out = Vec::with_capacity(exprs.len());
        for e in &exprs {
            out.push(eval(e, row, &table.columns)?);
        }
        out_rows.push(out);
    }
    Ok(QueryResult {
        columns: metas,
        rows: out_rows,
        command_tag: tag,
    })
}

/// Posições das linhas que passam no filtro, em ordem. Usa o índice quando ele responde.
fn matching_positions(table: &Table, filter: Option<&Expr>) -> Result<Vec<usize>> {
    let cols = table.columns.as_slice();
    let candidates = candidates(table, filter).unwrap_or_else(|| (0..table.rows().len()).collect());
    let mut out = Vec::new();
    for p in candidates {
        let row = &table.rows()[p];
        let keep = match filter {
            None => true,
            Some(f) => passes(&eval(f, row, cols)?),
        };
        if keep {
            out.push(p);
        }
    }
    Ok(out)
}

/// Para cada valor da linha de entrada, o índice da coluna da tabela que ele preenche.
fn insert_targets(
    table: &Table,
    columns: Option<&[String]>,
    rows: &[Vec<Option<Value>>],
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
            // Sem lista de colunas, valores faltantes ficam NULL (como no Postgres).
            // Com lista, a contagem precisa bater.
            Ordering::Less if columns.is_some() => {
                return Err(Error::new(
                    sqlstate::SYNTAX_ERROR,
                    "INSERT has more target columns than expressions",
                ));
            }
            Ordering::Less => {}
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

/// Monta a linha. Coluna sem valor (faltante ou `DEFAULT`) usa `serial`, o padrão ou NULL.
fn build_row(
    table: &Table,
    targets: &[usize],
    values: Vec<Option<Value>>,
    serials: &mut [Option<i64>],
    instant: i64,
) -> Result<Vec<Value>> {
    let mut given: Vec<Option<Value>> = vec![None; table.columns.len()];
    for (target, value) in targets.iter().zip(values) {
        given[*target] = value;
    }
    let mut row = Vec::with_capacity(table.columns.len());
    for (i, (col, value)) in table.columns.iter().zip(given).enumerate() {
        let value = match value {
            Some(v) => v,
            None => column_default(col, &mut serials[i], instant)?,
        };
        row.push(assign_value(col, &table.name, value)?);
    }
    Ok(row)
}

/// Valor de uma coluna sem valor explícito: o próximo `serial`, o padrão, ou NULL.
fn column_default(col: &Column, serial: &mut Option<i64>, instant: i64) -> Result<Value> {
    match serial {
        // Como antes: o contador avança mesmo se a coerção falhar.
        Some(next) => {
            let v = *next;
            *next += 1;
            Value::Int8(v).coerce_to(col.ty)
        }
        None => match &col.default {
            None => Ok(Value::Null),
            Some(ColumnDefault::Literal(v)) => Ok(v.clone()),
            Some(ColumnDefault::Agora) => now_for(col.ty, instant),
        },
    }
}

/// Aplica as regras de uma coluna a um valor: NOT NULL, tipo e limite de `varchar(n)`.
fn assign_value(col: &Column, table: &str, value: Value) -> Result<Value> {
    if value.is_null() {
        if col.not_null {
            return Err(Error::new(
                sqlstate::NOT_NULL_VIOLATION,
                format!(
                    "null value in column \"{}\" of relation \"{table}\" violates not-null constraint",
                    col.name
                ),
            ));
        }
        return Ok(Value::Null);
    }
    let value = value.coerce_to(col.ty)?;
    if let (Value::Text(text), Some(max)) = (&value, col.max_len)
        && text.chars().count() > max
    {
        return Err(Error::new(
            sqlstate::STRING_DATA_RIGHT_TRUNCATION,
            format!("value too long for type character varying({max})"),
        ));
    }
    Ok(value)
}

/// Chave primária: a chave da linha, se a tabela tem chave. Falha se ela já existe na tabela
/// ou entre as linhas anteriores do mesmo INSERT (`pending`).
fn check_primary_key(
    table: &Table,
    pending: &HashSet<IndexKey>,
    row: &[Value],
) -> Result<Option<IndexKey>> {
    let Some(col) = table.pk_column() else {
        return Ok(None);
    };
    // A coluna de chave é NOT NULL, então a chave existe sempre.
    let Some(key) = IndexKey::stored(&row[col]) else {
        return Ok(None);
    };
    if table.pk_lookup(&key).is_some() || pending.contains(&key) {
        return Err(Error::new(
            sqlstate::UNIQUE_VIOLATION,
            format!(
                "duplicate key value violates unique constraint \"{}_pkey\"",
                table.name
            ),
        ));
    }
    Ok(Some(key))
}

fn select_rows(db: &Database, session: &Session, select: &Select) -> Result<QueryResult> {
    if !select.joins.is_empty() {
        return select_join_rows(db, session, select);
    }
    let origin = match &select.from {
        Some(name) => Some(db.table_to_read(name, session.search_path(), session.database())?),
        None => None,
    };
    let table = origin.as_deref();
    let empty_cols: &[Column] = &[];
    let cols = table.map_or(empty_cols, |t| t.columns.as_slice());

    // Checagem estática: erros de coluna e de tipo aparecem mesmo sem linhas.
    check_select(select, table)?;

    // Sem FROM, a consulta age sobre uma única linha vazia (como `SELECT 1`).
    let unit_row: Vec<Vec<Value>> = vec![Vec::new()];
    let source: Vec<&Vec<Value>> = match table {
        Some(t) => match candidates(t, select.filter.as_ref()) {
            Some(positions) => positions.into_iter().map(|p| &t.rows()[p]).collect(),
            None => t.rows().iter().collect(),
        },
        None => unit_row.iter().collect(),
    };

    // 1. Filtro (WHERE).
    let selected = filter_rows(select, source, cols)?;
    finish(select, table, cols, selected)
}

/// SELECT com JOIN: resolve os nomes, junta as linhas e segue pelo caminho comum.
fn select_join_rows(db: &Database, session: &Session, select: &Select) -> Result<QueryResult> {
    let (resolved, join) = join::resolve_query(select, db, session)?;
    check_select(&resolved, Some(&join.vista))?;
    // Predicados de uma só fonte filtram a fonte antes do join; o resto fica no WHERE.
    let (pre, rest) = join::push_down_filter(&resolved, &join);
    let rows = join::joined_rows(&resolved, &join, db, session, &pre)?;
    let mut resolved = resolved;
    resolved.filter = rest;
    let cols = join.vista.columns.as_slice();
    let selected = filter_rows(&resolved, rows.iter().collect(), cols)?;
    finish(&resolved, Some(&join.vista), cols, selected)
}

/// WHERE: mantém as linhas cuja condição é verdadeira, na ordem recebida.
fn filter_rows<'a>(
    select: &Select,
    source: Vec<&'a Vec<Value>>,
    cols: &[Column],
) -> Result<Vec<&'a Vec<Value>>> {
    let mut selected = Vec::new();
    for row in source {
        let keep = match &select.filter {
            None => true,
            Some(f) => passes(&eval(f, row, cols)?),
        };
        if keep {
            selected.push(row);
        }
    }
    Ok(selected)
}

/// Depois do WHERE: agregado, ordenação, limite e projeção. Igual para tabela única e JOIN.
fn finish(
    select: &Select,
    table: Option<&Table>,
    cols: &[Column],
    mut selected: Vec<&Vec<Value>>,
) -> Result<QueryResult> {
    // Agregação, GROUP BY, HAVING e DISTINCT têm caminho próprio.
    if is_aggregate_query(select) || select.distinct.is_some() {
        let (metas, exprs) = projection(select, table)?;
        return if is_aggregate_query(select) {
            group::finish_grouped(select, table, metas, exprs, cols, selected)
        } else {
            group::finish_rows(select, metas, exprs, cols, selected)
        };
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
    let offset = constant_count(select.offset.as_ref(), "2201X", "OFFSET")?.unwrap_or(0);
    let limit = constant_count(select.limit.as_ref(), "2201W", "LIMIT")?.unwrap_or(usize::MAX);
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

/// Prepara um statement para a execução: resolve JOIN e funções (com a coerção de literais, que
/// precisa dos nomes resolvidos) e troca as subconsultas de `IN` pelos seus valores.
fn prepare_fn(stmt: Statement, db: &Database, session: &Session) -> Result<Statement> {
    let stmt = join::resolver_stmt(stmt, db, session)?;
    let mut stmt = resolve_functions(stmt, db, session)?;
    apply_tz(&mut stmt, session.tz());
    let mut error = None;
    for_each_expr_mut(&mut stmt, &mut |top| {
        visit_mut(top, &mut |e| {
            if error.is_none()
                && let Err(err) = materialize_in(e, db, session)
            {
                error = Some(err);
            }
        });
    });
    match error {
        Some(err) => Err(err),
        None => Ok(stmt),
    }
}

/// Acrescenta o fuso da sessão como terceiro argumento de `date_part` e `date_trunc`. A
/// avaliação não vê a sessão, então o fuso vai no próprio plano.
fn apply_tz(stmt: &mut Statement, tz: chrono_tz::Tz) {
    match stmt {
        Statement::Select(s) => tz_in_select(s, tz),
        Statement::Returning {
            stmt: internal,
            items,
        } => {
            apply_tz(internal, tz);
            for item in items {
                if let SelectItem::Expr { expr, .. } = item {
                    tz_in_expr(expr, tz);
                }
            }
        }
        other => for_each_expr_mut(other, &mut |e| tz_in_expr(e, tz)),
    }
}

fn tz_in_select(s: &mut Select, tz: chrono_tz::Tz) {
    for_each_root_mut(s, &mut |e| tz_in_expr(e, tz));
}

fn tz_in_expr(e: &mut Expr, tz: chrono_tz::Tz) {
    visit_mut(e, &mut |n| match n {
        Expr::Call { name, args }
            if matches!(&**name, "date_part" | "date_trunc") && args.len() == 2 =>
        {
            let mut new_items: Vec<Expr> = args.to_vec();
            new_items.push(Expr::Literal(Value::Text(tz.name().to_owned())));
            *args = new_items.into_boxed_slice();
        }
        Expr::InSubquery { select, .. } => tz_in_select(select, tz),
        _ => {}
    });
}

/// `expr [NOT] IN (SELECT ...)` vira `InList`, com os valores da subconsulta, que roda uma vez
/// (não é correlacionada).
fn materialize_in(e: &mut Expr, db: &Database, session: &Session) -> Result<()> {
    let Expr::InSubquery {
        expr,
        select,
        negated,
    } = e
    else {
        return Ok(());
    };
    let Statement::Select(sub) = prepare_fn(Statement::Select(select.clone()), db, session)? else {
        return Err(Error::new(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "feature not supported: subconsulta de IN",
        ));
    };
    let result = select_rows(db, session, &sub)?;
    if result.columns.len() != 1 {
        return Err(Error::new(
            sqlstate::SYNTAX_ERROR,
            "subquery has too many columns",
        ));
    }
    let list: Box<[Expr]> = result
        .rows
        .into_iter()
        .map(|row| Expr::Literal(row.into_iter().next().unwrap_or(Value::Null)))
        .collect();
    *e = Expr::InList {
        expr: expr.clone(),
        list,
        negated: *negated,
    };
    Ok(())
}

/// Posições das linhas que podem casar com o filtro, pelo índice da chave primária.
/// `None` quer dizer varredura completa. O filtro inteiro é avaliado depois sobre essas linhas,
/// então o resultado é o mesmo da varredura.
fn candidates(table: &Table, filter: Option<&Expr>) -> Option<Vec<usize>> {
    let probe = key_of_filter(table, filter?)?;
    match probe {
        Probe::Scan => None,
        Probe::NoRow => Some(Vec::new()),
        Probe::Key(key) => Some(table.pk_lookup(&key).into_iter().collect()),
    }
}

/// Procura `chave = valor` no filtro, direto ou dentro de um `AND`. Só a coluna da chave conta.
fn key_of_filter(table: &Table, filter: &Expr) -> Option<Probe> {
    match filter {
        Expr::And(a, b) => key_of_filter(table, a).or_else(|| key_of_filter(table, b)),
        Expr::Compare {
            op: CmpOp::Eq,
            left,
            right,
        } => {
            let pk = table.pk_column()?;
            let name = &table.columns[pk].name;
            let value = match (left.as_ref(), right.as_ref()) {
                (Expr::Column(c), Expr::Literal(v)) | (Expr::Literal(v), Expr::Column(c))
                    if c == name =>
                {
                    v
                }
                _ => return None,
            };
            Some(IndexKey::probe(value, table.columns[pk].ty))
        }
        _ => None,
    }
}

/// Avalia `LIMIT`/`OFFSET`: `None` quando ausente ou `NULL`; erro se negativo ou não inteiro.
pub(crate) fn constant_count(
    e: Option<&Expr>,
    negative_code: &'static str,
    what: &str,
) -> Result<Option<usize>> {
    let Some(e) = e else { return Ok(None) };
    match eval(e, &[], &[])? {
        Value::Null => Ok(None),
        Value::Int4(n) if n >= 0 => Ok(Some(n as usize)),
        Value::Int8(n) if n >= 0 => Ok(Some(usize::try_from(n).unwrap_or(usize::MAX))),
        Value::Int4(_) | Value::Int8(_) => Err(Error::new(
            negative_code,
            format!("{what} must not be negative"),
        )),
        other => Err(Error::new(
            sqlstate::DATATYPE_MISMATCH,
            format!(
                "argument of {what} must be type bigint, not type {}",
                type_label(other.data_type())
            ),
        )),
    }
}

fn type_label(ty: Option<DataType>) -> &'static str {
    ty.map_or("unknown", DataType::name)
}

/// Verificação de tipos antes da execução, como o planejador do Postgres faz.
fn check_select(select: &Select, table: Option<&Table>) -> Result<()> {
    if let Some(f) = &select.filter {
        if any_node(f, &|e| matches!(e, Expr::Aggregate { .. })) {
            return Err(Error::new(
                sqlstate::GROUPING_ERROR,
                "aggregate functions are not allowed in WHERE",
            ));
        }
        expect_boolean(check_expr(f, table)?, "WHERE")?;
    }
    for join in &select.joins {
        if let Some(on) = &join.on {
            if any_node(on, &|e| matches!(e, Expr::Aggregate { .. })) {
                return Err(Error::new(
                    sqlstate::GROUPING_ERROR,
                    "aggregate functions are not allowed in JOIN conditions",
                ));
            }
            expect_boolean(check_expr(on, table)?, "JOIN/ON")?;
        }
    }
    for g in &select.group_by {
        if any_node(g, &|e| matches!(e, Expr::Aggregate { .. })) {
            return Err(Error::new(
                sqlstate::GROUPING_ERROR,
                "aggregate functions are not allowed in GROUP BY",
            ));
        }
        check_expr(g, table)?;
    }
    if let Some(h) = &select.having {
        expect_boolean(check_expr(h, table)?, "HAVING")?;
    }
    if let Some(Distinct::DistinctOn(es)) = &select.distinct {
        for e in es {
            check_expr(e, table)?;
        }
    }
    for o in &select.order_by {
        check_expr(&o.expr, table)?;
    }
    for item in &select.projection {
        if let SelectItem::Expr { expr, .. } = item {
            check_expr(expr, table)?;
        }
    }
    Ok(())
}

/// Tipo estático de uma expressão. `None` quando é `NULL` (compatível com qualquer tipo).
fn check_expr(expr: &Expr, table: Option<&Table>) -> Result<Option<DataType>> {
    Ok(match expr {
        Expr::Cast { expr, ty } => {
            check_expr(expr, table)?;
            Some(*ty)
        }
        Expr::Column(name) => Some(column(name, table)?.ty),
        Expr::Literal(v) => v.data_type(),
        Expr::Function(name) => match name.as_str() {
            "version" | "current_schema" | "current_database" => Some(DataType::Text),
            "now" | "current_timestamp" => Some(DataType::TimestampTz),
            other => return Err(undefined_function(other)),
        },
        // Tipo do parâmetro só é conhecido com o bind (etapa 2).
        Expr::Param(_) => None,
        Expr::Default => return Err(default_outside_insert()),
        Expr::Not(e) => {
            expect_boolean(check_expr(e, table)?, "NOT")?;
            Some(DataType::Bool)
        }
        Expr::And(a, b) | Expr::Or(a, b) => {
            expect_boolean(check_expr(a, table)?, "AND/OR")?;
            expect_boolean(check_expr(b, table)?, "AND/OR")?;
            Some(DataType::Bool)
        }
        Expr::Arith { left, right, .. } => {
            let (l, r) = (check_expr(left, table)?, check_expr(right, table)?);
            match (l, r) {
                (Some(l), Some(r)) if !(is_numeric(l) && is_numeric(r)) => {
                    return Err(Error::new(
                        sqlstate::UNDEFINED_FUNCTION,
                        format!("operator does not exist: {} + {}", l.name(), r.name()),
                    ));
                }
                (Some(l), Some(r)) => Some(arith_type(l, r)),
                // Parâmetro sem tipo ainda: o tipo do resultado fica em aberto.
                _ => None,
            }
        }
        Expr::Compare { left, right, .. } => {
            let (l, r) = (check_expr(left, table)?, check_expr(right, table)?);
            if let (Some(l), Some(r)) = (l, r)
                && !comparable(l, r)
            {
                return Err(Error::new(
                    sqlstate::UNDEFINED_FUNCTION,
                    format!("operator does not exist: {} = {}", l.name(), r.name()),
                ));
            }
            Some(DataType::Bool)
        }
        Expr::IsNull { expr, .. } => {
            check_expr(expr, table)?;
            Some(DataType::Bool)
        }
        Expr::Aggregate { func, arg } => {
            if let Some(inner) = arg.as_deref()
                && any_node(inner, &|e| matches!(e, Expr::Aggregate { .. }))
            {
                return Err(Error::new(
                    sqlstate::GROUPING_ERROR,
                    "aggregate function calls cannot be nested",
                ));
            }
            check_aggregate(*func, arg.as_deref(), table)?
        }
        Expr::Like { expr, pattern, .. } => {
            for e in [expr.as_ref(), pattern.as_ref()] {
                match check_expr(e, table)? {
                    None | Some(DataType::Text) => {}
                    Some(t) => return Err(undefined_like(t)),
                }
            }
            Some(DataType::Bool)
        }
        Expr::Call { name, args } => check_call(name, args, table)?,
        Expr::InSubquery { expr, .. } => {
            check_expr(expr, table)?;
            Some(DataType::Bool)
        }
        Expr::InList { expr, list, .. } => {
            let l = check_expr(expr, table)?;
            for item in list.iter() {
                let r = check_expr(item, table)?;
                if let (Some(l), Some(r)) = (l, r)
                    && !comparable(l, r)
                {
                    return Err(Error::new(
                        sqlstate::UNDEFINED_FUNCTION,
                        format!("operator does not exist: {} = {}", l.name(), r.name()),
                    ));
                }
            }
            Some(DataType::Bool)
        }
        Expr::Case { whens, default } => {
            let mut ty: Option<DataType> = None;
            let mut results: Vec<&Expr> = Vec::with_capacity(whens.len() + 1);
            for (c, x) in whens {
                check_expr(c, table)?;
                results.push(x);
            }
            results.extend(default.as_deref());
            for x in results {
                if let Some(t) = check_expr(x, table)? {
                    ty = Some(match ty {
                        None => t,
                        Some(current) => common_type(current, t).ok_or_else(|| {
                            Error::new(
                                sqlstate::DATATYPE_MISMATCH,
                                format!(
                                    "CASE types {} and {} cannot be matched",
                                    current.name(),
                                    t.name()
                                ),
                            )
                        })?,
                    });
                }
            }
            ty
        }
        Expr::Coalesce(args) => {
            let mut ty: Option<DataType> = None;
            for a in args {
                if let Some(t) = check_expr(a, table)? {
                    ty = Some(match ty {
                        None => t,
                        Some(current) => common_type(current, t).ok_or_else(|| {
                            Error::new(
                                sqlstate::DATATYPE_MISMATCH,
                                format!(
                                    "COALESCE types {} and {} cannot be matched",
                                    current.name(),
                                    t.name()
                                ),
                            )
                        })?,
                    });
                }
            }
            ty
        }
    })
}

fn undefined_like(t: DataType) -> Error {
    Error::new(
        sqlstate::UNDEFINED_FUNCTION,
        format!("operator does not exist: {} ~~ text", t.name()),
    )
}

/// Tipo comum de duas expressões de `coalesce`: o mesmo ty, inteiros juntos viram `int8`,
/// e inteiro com `float8` vira `float8`. Outros pares não têm tipo comum.
fn common_type(a: DataType, b: DataType) -> Option<DataType> {
    use DataType::*;
    match (a, b) {
        (x, y) if x == y => Some(x),
        (Int4 | Int8, Int4 | Int8) => Some(Int8),
        (Int4 | Int8 | Float8, Int4 | Int8 | Float8) => Some(Float8),
        _ => None,
    }
}

/// Tipo estático de uma expressão sobre as colunas `cols`, quando dá para saber sem o valor.
/// Usado pelo `coalesce`, que precisa devolver o valor no tipo do resultado mesmo quando o
/// primeiro valor é NULL.
fn static_type(e: &Expr, cols: &[Column]) -> Option<DataType> {
    match e {
        Expr::Column(name) => cols.iter().find(|c| &c.name == name).map(|c| c.ty),
        Expr::Literal(v) => v.data_type(),
        Expr::Case { whens, default } => whens
            .iter()
            .map(|(_, x)| x)
            .chain(default.as_deref())
            .filter_map(|x| static_type(x, cols))
            .reduce(|a, b| common_type(a, b).unwrap_or(a)),
        Expr::Coalesce(args) => args
            .iter()
            .filter_map(|a| static_type(a, cols))
            .reduce(|a, b| common_type(a, b).unwrap_or(a)),
        Expr::Call { name, args } => match (&**name, args.get(1)) {
            ("date_part", _) => Some(DataType::Float8),
            ("date_trunc", Some(a)) => static_type(a, cols),
            _ => None,
        },
        _ => None,
    }
}

/// Casamento de LIKE. O padrão vira uma sequência de tokens (qualquer sequência, um caractere,
/// ou literal). `ILIKE` compara sem diferença de maiúsculas.
fn like_match(text: &str, default: &str, without_case: bool) -> Result<bool> {
    #[derive(Clone, Copy)]
    enum Tok {
        Any,
        One,
        Char(char),
        /// Barra invertida no fim do padrão: erro, mas só quando o casamento chega até ela,
        /// como no Postgres (`'Ana' LIKE 'abc\\'` dá falso).
        Invalid,
    }
    let (text, default) = if without_case {
        (text.to_lowercase(), default.to_lowercase())
    } else {
        (text.to_owned(), default.to_owned())
    };
    let mut tokens = Vec::new();
    let mut it = default.chars();
    while let Some(c) = it.next() {
        tokens.push(match c {
            '%' => Tok::Any,
            '_' => Tok::One,
            '\\' => match it.next() {
                Some(x) => Tok::Char(x),
                None => Tok::Invalid,
            },
            x => Tok::Char(x),
        });
    }
    let t: Vec<char> = text.chars().collect();
    let (mut i, mut j) = (0usize, 0usize);
    // Último `%` visto e a posição do texto em que ele começou a casar.
    let mut star: Option<(usize, usize)> = None;
    let error = || {
        Error::new(
            sqlstate::INVALID_ESCAPE_SEQUENCE,
            "LIKE pattern must not end with escape character",
        )
    };
    while i < t.len() {
        match tokens.get(j) {
            Some(Tok::Invalid) => return Err(error()),
            Some(Tok::Any) => {
                star = Some((j, i));
                j += 1;
            }
            Some(Tok::One) => {
                i += 1;
                j += 1;
            }
            Some(Tok::Char(c)) if *c == t[i] => {
                i += 1;
                j += 1;
            }
            _ => match star {
                Some((ej, ei)) => {
                    j = ej + 1;
                    i = ei + 1;
                    star = Some((ej, ei + 1));
                }
                None => return Ok(false),
            },
        }
    }
    Ok(tokens[j..].iter().all(|t| matches!(t, Tok::Any)))
}

/// Tipo do resultado de uma agregação. `count` é `int8`; `max` e `min` herdam o tipo da coluna;
/// `sum` de `int4` vira `int8`, e de `float8` continua `float8`.
fn check_aggregate(
    func: AggFunc,
    arg: Option<&Expr>,
    table: Option<&Table>,
) -> Result<Option<DataType>> {
    let arg_ty = match arg {
        Some(a) => check_expr(a, table)?,
        None if func == AggFunc::Count => return Ok(Some(DataType::Int8)),
        None => {
            return Err(Error::new(
                sqlstate::SYNTAX_ERROR,
                format!("{}(*) is not valid, only count(*) takes *", func.name()),
            ));
        }
    };
    if func == AggFunc::Count {
        return Ok(Some(DataType::Int8));
    }
    let Some(ty) = arg_ty else {
        return Ok(None);
    };
    match (func, ty) {
        (AggFunc::Max | AggFunc::Min, DataType::Bool) => Err(undefined_aggregate(func, ty)),
        (AggFunc::Max | AggFunc::Min, t) => Ok(Some(t)),
        (AggFunc::Sum, DataType::Int2 | DataType::Int4) => Ok(Some(DataType::Int8)),
        (AggFunc::Sum, DataType::Float8) => Ok(Some(DataType::Float8)),
        (AggFunc::Sum, DataType::Int8) => Ok(Some(DataType::Numeric)),
        (_, t) => Err(undefined_aggregate(func, t)),
    }
}

/// Tipo de uma chamada de função escalar (`date_part`, `date_trunc`), conferido antes da execução.
fn check_call(name: &str, args: &[Expr], table: Option<&Table>) -> Result<Option<DataType>> {
    let types = args
        .iter()
        .map(|a| check_expr(a, table))
        .collect::<Result<Vec<_>>>()?;
    let text = |t: &Option<DataType>| matches!(t, None | Some(DataType::Text));
    let date = |t: &Option<DataType>| {
        matches!(t, None | Some(DataType::Timestamp | DataType::TimestampTz))
    };
    // O terceiro argumento, o fuso, é acrescentado depois (ver `apply_tz`).
    match (name, types.as_slice()) {
        ("date_part", [f, d] | [f, d, _]) if text(f) && date(d) => Ok(Some(DataType::Float8)),
        ("date_trunc", [f, d] | [f, d, _]) if text(f) && date(d) => Ok(*d),
        _ => {
            let list: Vec<&str> = types.iter().map(|t| type_label(*t)).collect();
            Err(Error::new(
                sqlstate::UNDEFINED_FUNCTION,
                format!("function {name}({}) does not exist", list.join(", ")),
            ))
        }
    }
}

/// `date_part` e `date_trunc` sobre um valor. NULL em qualquer argumento dá NULL.
fn date_call(name: &str, vals: &[Value]) -> Result<Value> {
    let undefined_value = || {
        Error::new(
            sqlstate::UNDEFINED_FUNCTION,
            format!("function {name} does not exist"),
        )
    };
    // Terceiro argumento, quando presente, é o fuso da sessão (ver `apply_tz`).
    let (field_name, origin, tz_arg) = match vals {
        [c, o] => (c, o, None),
        [c, o, f] => (c, o, Some(f)),
        _ => return Err(undefined_value()),
    };
    if field_name.is_null() || origin.is_null() {
        return Ok(Value::Null);
    }
    let Value::Text(unit) = field_name else {
        return Err(undefined_value());
    };
    let unit = unit.to_ascii_lowercase();
    let tz = match tz_arg {
        Some(Value::Text(name)) => crate::datetime::tz_by_name(name).unwrap_or(chrono_tz::UTC),
        _ => chrono_tz::UTC,
    };
    let (us_utc, ty, with_tz) = match origin {
        Value::Timestamp(us) => (*us, "timestamp without time zone", false),
        Value::TimestampTz(us) => (*us, "timestamp with time zone", true),
        _ => return Err(undefined_value()),
    };
    // Campos e truncamento são calculados no horário local do fuso, como no PostgreSQL. `epoch`
    // é o instante em si, sem o fuso.
    let us = if with_tz && unit != "epoch" {
        us_utc + crate::datetime::offset_us(tz, us_utc)
    } else {
        us_utc
    };
    let unrecognized = || {
        Error::new(
            sqlstate::INVALID_PARAMETER_VALUE,
            format!("unit \"{unit}\" not recognized for type {ty}"),
        )
    };
    match name {
        "date_part" => crate::datetime::parte(&unit, us)
            .map(Value::Float8)
            .ok_or_else(unrecognized),
        "date_trunc" => crate::datetime::truncate(&unit, us)
            .map(|v| {
                if with_tz {
                    Value::TimestampTz(crate::datetime::of_local(v, tz))
                } else {
                    Value::Timestamp(v)
                }
            })
            .ok_or_else(unrecognized),
        _ => Err(undefined_value()),
    }
}

fn undefined_aggregate(func: AggFunc, ty: DataType) -> Error {
    Error::new(
        sqlstate::UNDEFINED_FUNCTION,
        format!("function {}({}) does not exist", func.name(), ty.name()),
    )
}

/// Verdadeiro se algum nó da expressão satisfaz `pred`, descendo nos filhos.
pub(crate) fn any_node(e: &Expr, pred: &dyn Fn(&Expr) -> bool) -> bool {
    if pred(e) {
        return true;
    }
    match e {
        Expr::Not(x) | Expr::IsNull { expr: x, .. } => any_node(x, pred),
        Expr::And(a, b) | Expr::Or(a, b) => any_node(a, pred) || any_node(b, pred),
        Expr::Compare { left, right, .. } => any_node(left, pred) || any_node(right, pred),
        Expr::Aggregate { arg: Some(a), .. } => any_node(a, pred),
        Expr::Like { expr, pattern, .. } => any_node(expr, pred) || any_node(pattern, pred),
        Expr::Coalesce(xs) => xs.iter().any(|x| any_node(x, pred)),
        Expr::Case { whens, default } => {
            whens
                .iter()
                .any(|(c, x)| any_node(c, pred) || any_node(x, pred))
                || default.as_deref().is_some_and(|d| any_node(d, pred))
        }
        Expr::Cast { expr, .. } => any_node(expr, pred),
        Expr::Call { args, .. } => args.iter().any(|x| any_node(x, pred)),
        Expr::InSubquery { expr, .. } => any_node(expr, pred),
        Expr::InList { expr, list, .. } => {
            any_node(expr, pred) || list.iter().any(|x| any_node(x, pred))
        }
        Expr::Arith { left, right, .. } => any_node(left, pred) || any_node(right, pred),
        Expr::Column(_)
        | Expr::Literal(_)
        | Expr::Param(_)
        | Expr::Default
        | Expr::Function(_)
        | Expr::Aggregate { arg: None, .. } => false,
    }
}

/// Consulta agrupada: tem GROUP BY, HAVING, ou agregado na projeção ou no ORDER BY.
pub(crate) fn is_aggregate_query(select: &Select) -> bool {
    let aggregate = |e: &Expr| matches!(e, Expr::Aggregate { .. });
    !select.group_by.is_empty()
        || select.having.is_some()
        || select.projection.iter().any(|item| match item {
            SelectItem::Expr { expr, .. } => any_node(expr, &aggregate),
            SelectItem::Wildcard | SelectItem::QualifiedWildcard(_) => false,
        })
        || select
            .order_by
            .iter()
            .any(|o| any_node(&o.expr, &aggregate))
}

/// Calcula uma agregação sobre as linhas filtradas. NULL não entra em `max`, `min`, `sum` e
/// `count(expr)`; sobre zero linhas, `count` dá 0 e as demais dão NULL.
pub(crate) fn aggregate(
    func: AggFunc,
    arg: Option<&Expr>,
    rows: &[&Vec<Value>],
    cols: &[Column],
) -> Result<Value> {
    let Some(arg) = arg else {
        return Ok(Value::Int8(rows.len() as i64));
    };
    let mut values = Vec::with_capacity(rows.len());
    for row in rows {
        let v = eval(arg, row, cols)?;
        if !v.is_null() {
            values.push(v);
        }
    }
    match func {
        AggFunc::Count => Ok(Value::Int8(values.len() as i64)),
        AggFunc::Max | AggFunc::Min => {
            let mut best: Option<Value> = None;
            for v in values {
                best = Some(match best {
                    None => v,
                    Some(current) => {
                        let swap = match current.sql_cmp(&v)? {
                            Some(Ordering::Less) => func == AggFunc::Max,
                            Some(Ordering::Greater) => func == AggFunc::Min,
                            _ => false,
                        };
                        if swap { v } else { current }
                    }
                });
            }
            Ok(best.unwrap_or(Value::Null))
        }
        AggFunc::Sum => {
            if values.is_empty() {
                return Ok(Value::Null);
            }
            if values.iter().any(|v| matches!(v, Value::Float8(_))) {
                let total: f64 = values
                    .iter()
                    .map(|v| match v {
                        Value::Float8(f) => *f,
                        Value::Int4(n) => f64::from(*n),
                        Value::Int8(n) => *n as f64,
                        _ => 0.0,
                    })
                    .sum();
                return Ok(Value::Float8(total));
            }
            // `sum(bigint)` dá `numeric`: a soma não estoura em `i128`.
            if values.iter().any(|v| matches!(v, Value::Int8(_))) {
                let total: i128 = values
                    .iter()
                    .map(|v| match v {
                        Value::Int8(n) => i128::from(*n),
                        Value::Int4(n) => i128::from(*n),
                        _ => 0,
                    })
                    .sum();
                return Ok(Value::Numeric(total));
            }
            let mut total: i64 = 0;
            for v in &values {
                let n = match v {
                    Value::Int4(n) => i64::from(*n),
                    _ => 0,
                };
                total = total.checked_add(n).ok_or_else(|| {
                    Error::new(sqlstate::NUMERIC_VALUE_OUT_OF_RANGE, "bigint out of range")
                })?;
            }
            Ok(Value::Int8(total))
        }
    }
}

fn expect_boolean(ty: Option<DataType>, context: &str) -> Result<()> {
    match ty {
        None | Some(DataType::Bool) => Ok(()),
        Some(t) => Err(Error::new(
            sqlstate::DATATYPE_MISMATCH,
            format!(
                "argument of {context} must be type boolean, not type {}",
                t.name()
            ),
        )),
    }
}

/// Tipo do resultado de `+` e `-`: `float` contamina, `bigint` vence `integer`, e `smallint`
/// com `smallint` continua `smallint`.
pub(crate) fn arith_type(l: DataType, r: DataType) -> DataType {
    if l == DataType::Float8 || r == DataType::Float8 {
        DataType::Float8
    } else if l == DataType::Int8 || r == DataType::Int8 {
        DataType::Int8
    } else if l == DataType::Int2 && r == DataType::Int2 {
        DataType::Int2
    } else {
        DataType::Int4
    }
}

/// `x + y` e `x - y` como o Postgres: `NULL` propaga e o estouro dá `22003`.
fn arith(op: ArithOp, x: &Value, y: &Value) -> Result<Value> {
    if x.is_null() || y.is_null() {
        return Ok(Value::Null);
    }
    let int = |v: &Value| match v {
        Value::Int4(n) => Some(i64::from(*n)),
        Value::Int8(n) => Some(*n),
        _ => None,
    };
    if let (Some(a), Some(b)) = (int(x), int(y)) {
        let big = matches!(x, Value::Int8(_)) || matches!(y, Value::Int8(_));
        let r = match op {
            ArithOp::Add => a.checked_add(b),
            ArithOp::Sub => a.checked_sub(b),
        };
        let overflow_error = |ty: &str| {
            Error::new(
                sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
                format!("{ty} out of range"),
            )
        };
        return match (r, big) {
            (Some(r), true) => Ok(Value::Int8(r)),
            (Some(r), false) => i32::try_from(r)
                .map(Value::Int4)
                .map_err(|_| overflow_error("integer")),
            (None, _) => Err(overflow_error("bigint")),
        };
    }
    let real = |v: &Value| match v {
        Value::Float8(f) => Some(*f),
        Value::Int4(n) => Some(f64::from(*n)),
        Value::Int8(n) => Some(*n as f64),
        _ => None,
    };
    if let (Some(a), Some(b)) = (real(x), real(y)) {
        let r = match op {
            ArithOp::Add => a + b,
            ArithOp::Sub => a - b,
        };
        if !r.is_finite() && a.is_finite() && b.is_finite() {
            return Err(Error::new(
                sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
                "value out of range: overflow",
            ));
        }
        return Ok(Value::Float8(r));
    }
    Err(Error::new(
        sqlstate::UNDEFINED_FUNCTION,
        "operator does not exist: aritmética em valor não numérico",
    ))
}

fn is_numeric(ty: DataType) -> bool {
    matches!(
        ty,
        DataType::Int2 | DataType::Int4 | DataType::Int8 | DataType::Float8 | DataType::Numeric
    )
}

/// Dois tipos se comparam se são ambos numéricos ou se são iguais.
fn comparable(a: DataType, b: DataType) -> bool {
    (is_numeric(a) && is_numeric(b)) || (is_time(a) && is_time(b)) || a == b
}

/// Cada chave estrangeira da filha: a linha nova tem de achar a referência (valores nulos
/// não são conferidos). `pending` são as linhas já aceitas no mesmo INSERT.
fn check_fks_row(
    db: &Database,
    child: &Table,
    (fs, ft): (&str, &str),
    row: &[Value],
    pending: &[Vec<Value>],
) -> Result<()> {
    for fk in child.fks() {
        let values: Vec<Value> = fk.columns.iter().map(|&c| row[c].clone()).collect();
        if values.iter().any(Value::is_null) {
            continue;
        }
        let exists_flag = if fk.parent_schema == fs && fk.parent_table == ft {
            // A própria linha conta: auto-referência (`parent` aponta para `id` da mesma linha).
            let in_own_row = fk
                .parent_columns
                .iter()
                .zip(&values)
                .all(|(c, v)| same_key(&row[*c], v));
            in_own_row
                || child.has_value(&fk.parent_columns, &values)
                || pending.iter().any(|r| {
                    fk.parent_columns
                        .iter()
                        .zip(&values)
                        .all(|(c, v)| same_key(&r[*c], v))
                })
        } else {
            db.table_in(&fk.parent_schema, &fk.parent_table)
                .is_some_and(|parent| parent.has_value(&fk.parent_columns, &values))
        };
        if !exists_flag {
            return Err(violation_insert(&child.name, &fk.name));
        }
    }
    Ok(())
}

/// UPDATE que muda a chave de uma linha pai: se alguma filha ainda aponta para a chave antiga,
/// é erro (`NO ACTION`/`RESTRICT`).
fn check_parent_key_updated(
    db: &Database,
    referencing: &[(String, String, ForeignKey)],
    old: &[Value],
    new_item: &[Value],
) -> Result<()> {
    for (cs, ct, fk) in referencing {
        let old_value: Vec<Value> = fk.parent_columns.iter().map(|&c| old[c].clone()).collect();
        let new_key: Vec<Value> = fk
            .parent_columns
            .iter()
            .map(|&c| new_item[c].clone())
            .collect();
        if old_value.iter().any(Value::is_null) || old_value == new_key {
            continue;
        }
        let Some(child) = db.table_in(cs, ct) else {
            continue;
        };
        if child.has_value(&fk.columns, &old_value) {
            return Err(constraint_violation(&fk.parent_table, &fk.name, ct));
        }
    }
    Ok(())
}

/// DELETE com chaves estrangeiras. Calcula tudo antes de gravar: quem aponta para as linhas
/// apagadas pode ter `NO ACTION` (erro), `CASCADE` (apaga junto, em cadeia) ou `SET NULL`.
fn delete_with_fks(
    db: &mut Database,
    target: (String, String),
    positions: Vec<usize>,
) -> Result<()> {
    use std::collections::{BTreeMap, BTreeSet};
    let mut delete: BTreeMap<(String, String), BTreeSet<usize>> = BTreeMap::new();
    let mut nulls: BTreeMap<(String, String), BTreeMap<usize, Vec<usize>>> = BTreeMap::new();
    let mut restricted: Vec<(String, String, usize, String, String)> = Vec::new();
    delete
        .entry(target.clone())
        .or_default()
        .extend(positions.iter().copied());
    let mut queue: Vec<((String, String), Vec<usize>)> = vec![(target, positions)];
    while let Some(((s, t), pos)) = queue.pop() {
        let parent = db
            .table_in(&s, &t)
            .expect("tabela localizada antes do DELETE");
        for (cs, ct, fk) in db.foreign_keys_to(&s, &t) {
            let Some(child) = db.table_in(&cs, &ct) else {
                continue;
            };
            // Chaves das linhas apagadas, como chaves indexáveis (Value não é Hash).
            let keys: HashSet<Vec<IndexKey>> = pos
                .iter()
                .filter_map(|&p| {
                    fk.parent_columns
                        .iter()
                        .map(|&c| IndexKey::stored(&parent.rows()[p][c]))
                        .collect()
                })
                .collect();
            for (pf, row) in child.rows().iter().enumerate() {
                let key: Option<Vec<IndexKey>> = fk
                    .columns
                    .iter()
                    .map(|&c| IndexKey::stored(&row[c]))
                    .collect();
                let Some(key) = key else {
                    continue;
                };
                if !keys.contains(&key) {
                    continue;
                }
                let child_key = (cs.clone(), ct.clone());
                match fk.on_delete {
                    FkAction::NoAction => {
                        restricted.push((cs.clone(), ct.clone(), pf, fk.name.clone(), t.clone()))
                    }
                    FkAction::Cascade => {
                        if delete.entry(child_key.clone()).or_default().insert(pf) {
                            queue.push((child_key, vec![pf]));
                        }
                    }
                    FkAction::SetNull => nulls
                        .entry(child_key)
                        .or_default()
                        .entry(pf)
                        .or_default()
                        .extend(fk.columns.iter().copied()),
                }
            }
        }
    }

    // NO ACTION: só conta se a filha não sai junto nesta mesma operação.
    for (cs, ct, pf, name, parent_t) in &restricted {
        let out = delete
            .get(&(cs.clone(), ct.clone()))
            .is_some_and(|s| s.contains(pf));
        if !out {
            return Err(constraint_violation(parent_t, name, ct));
        }
    }

    // Conferido tudo: primeiro os nulos (as posições ainda são as originais), depois os apagados.
    for ((s, t), rows) in &nulls {
        let removed_count = delete.get(&(s.clone(), t.clone()));
        let table = db.table_in(s, t).expect("filha localizada");
        let mut new_rows = Vec::new();
        for (&pos, cols) in rows {
            if removed_count.is_some_and(|a| a.contains(&pos)) {
                continue;
            }
            let mut row = table.rows()[pos].clone();
            for &c in cols {
                if table.columns[c].not_null {
                    return Err(Error::new(
                        sqlstate::NOT_NULL_VIOLATION,
                        format!(
                            "null value in column \"{}\" of relation \"{t}\" violates not-null constraint",
                            table.columns[c].name
                        ),
                    ));
                }
                row[c] = Value::Null;
            }
            new_rows.push((pos, row));
        }
        if !new_rows.is_empty() {
            db.table_in_mut(s, t)
                .expect("filha localizada")
                .replace(new_rows);
        }
    }
    for ((s, t), set) in delete {
        let positions: Vec<usize> = set.into_iter().collect();
        db.table_in_mut(&s, &t)
            .expect("tabela localizada")
            .delete(&positions);
    }
    Ok(())
}

fn is_time(ty: DataType) -> bool {
    matches!(ty, DataType::Timestamp | DataType::TimestampTz)
}

/// Texto sem tipo numa comparação vira um valor do tipo do outro lado, como no Postgres
/// (`where data >= '2026-01-01'`, `where id = '1'`, `now() > '2000-01-01'`). Texto que não
/// converte dá o erro do tipo, como lá.
fn coerce_text_literals(stmt: &mut Statement, db: &Database, session: &Session) -> Result<()> {
    // Com FROM, a condição usa nomes da fonte: resolve como no JOIN, ajusta contra a vista e
    // guarda a forma canônica (a resolução é idempotente, então a execução não muda).
    if let Statement::Update {
        table,
        assignments,
        filter,
        from: Some(origin),
    } = &*stmt
    {
        let sel = select_of_update(table, assignments, filter.as_ref(), origin);
        let (resolved, join) = join::resolve_query(&sel, db, session)?;
        let Some(mut condition_expr) = resolved.joins[0].on.clone() else {
            return Ok(());
        };
        adjust_tree(&mut condition_expr, Some(&join.vista))?;
        if let Statement::Update { filter, .. } = stmt {
            *filter = Some(condition_expr);
        }
        return Ok(());
    }
    let name = match &*stmt {
        Statement::Select(s) => s.from.clone(),
        Statement::Update { table, .. } | Statement::Delete { table, .. } => Some(table.clone()),
        Statement::Returning { stmt: inner, .. } => match &**inner {
            Statement::Update { table, .. } | Statement::Delete { table, .. } => {
                Some(table.clone())
            }
            _ => None,
        },
        _ => None,
    };
    let vista = match &*stmt {
        Statement::Select(s) if !s.joins.is_empty() => {
            Some(join::resolve_query(s, db, session)?.1.vista)
        }
        _ => None,
    };
    let table = match &vista {
        Some(v) => Some(v),
        None => name.and_then(|n| db.table(&n, session.search_path()).ok()),
    };
    let mut failure = None;
    for_each_expr_mut(stmt, &mut |top| {
        adjust_nodes(top, table, &mut failure);
    });
    failure.map_or(Ok(()), Err)
}

/// Ajusta os literais de texto de uma árvore contra as colunas de `table`.
fn adjust_tree(e: &mut Expr, table: Option<&Table>) -> Result<()> {
    let mut failure = None;
    adjust_nodes(e, table, &mut failure);
    failure.map_or(Ok(()), Err)
}

fn adjust_nodes(top: &mut Expr, table: Option<&Table>, failure: &mut Option<Error>) {
    visit_mut(top, &mut |node| match node {
        Expr::Compare { left, right, .. } => {
            adjust_literal(left, right, table, failure);
            adjust_literal(right, left, table, failure);
        }
        Expr::InList { expr, list, .. } => {
            for item in list.iter_mut() {
                adjust_literal(item, expr, table, failure);
                adjust_literal(expr, item, table, failure);
            }
        }
        _ => {}
    });
}

/// Se `lit` é texto e `other` tem tipo conhecido (coluna ou literal) que não é texto,
/// converte `lit` para esse tipo.
fn adjust_literal(
    lit: &mut Expr,
    other: &Expr,
    table: Option<&Table>,
    failure: &mut Option<Error>,
) {
    let Expr::Literal(Value::Text(text)) = lit else {
        return;
    };
    let ty = match other {
        Expr::Column(column) => table.and_then(|t| t.column_index(column).map(|i| t.columns[i].ty)),
        Expr::Literal(v) => v.data_type(),
        _ => None,
    };
    let Some(ty) = ty.filter(|t| *t != DataType::Text) else {
        return;
    };
    match Value::from_text(ty, text.as_str()) {
        Ok(v) => *lit = Expr::Literal(v),
        Err(e) => {
            failure.get_or_insert(e);
        }
    }
}

pub(crate) fn projection(
    select: &Select,
    table: Option<&Table>,
) -> Result<(Vec<ColumnMeta>, Vec<Expr>)> {
    projection_of(&select.projection, table)
}

/// Metadados e expressões de uma lista de itens de projeção (SELECT ou RETURNING).
fn projection_of(
    items: &[SelectItem],
    table: Option<&Table>,
) -> Result<(Vec<ColumnMeta>, Vec<Expr>)> {
    let mut metas = Vec::new();
    let mut exprs = Vec::new();
    for item in items {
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
            SelectItem::QualifiedWildcard(alias) => {
                return Err(Error::new(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    format!("wildcard de \"{alias}\" fora de um JOIN"),
                ));
            }
            SelectItem::Expr { expr, alias } => {
                let name = match (alias, expr) {
                    (Some(a), _) => a.clone(),
                    // Num JOIN a coluna chega como `alias.coluna`; o nome de saída é `coluna`.
                    (None, Expr::Column(c)) => c.rsplit('.').next().unwrap_or(c).to_owned(),
                    (None, Expr::Aggregate { func, .. }) => func.name().to_owned(),
                    (None, Expr::Coalesce(_)) => "coalesce".to_owned(),
                    (None, Expr::Case { .. }) => "case".to_owned(),
                    (None, Expr::Call { name, .. }) => name.to_string(),
                    (None, _) => "?column?".to_owned(),
                };
                metas.push(ColumnMeta {
                    name,
                    ty: check_expr(expr, table)?.unwrap_or(DataType::Text),
                });
                exprs.push(expr.clone());
            }
        }
    }
    Ok((metas, exprs))
}

fn column<'a>(name: &str, table: Option<&'a Table>) -> Result<&'a Column> {
    table
        .and_then(|t| t.column_index(name).map(|i| &t.columns[i]))
        .ok_or_else(|| match name.split_once('.') {
            // `tabela.coluna` que não casa com nenhuma tabela do FROM. Numa subconsulta, é uma
            // referência à consulta de fora (correlacionada), que o mirage ainda não suporta.
            Some((table, _)) => Error::new(
                sqlstate::UNDEFINED_TABLE,
                format!("missing FROM-clause entry for table \"{table}\""),
            ),
            None => Error::new(
                sqlstate::UNDEFINED_COLUMN,
                format!("column \"{name}\" does not exist"),
            ),
        })
}

/// Compara duas listas de chaves de ordenação. `NULL` é tratado como o maior valor,
/// igual ao Postgres: vem por último em `ASC` e primeiro em `DESC`.
pub(crate) fn compare_keys(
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
fn default_outside_insert() -> Error {
    Error::new(
        sqlstate::FEATURE_NOT_SUPPORTED,
        "DEFAULT is only allowed in VALUES of INSERT",
    )
}

pub(crate) fn eval(expr: &Expr, row: &[Value], cols: &[Column]) -> Result<Value> {
    Ok(match expr {
        Expr::Default => return Err(default_outside_insert()),
        Expr::Cast { expr, ty } => eval(expr, row, cols)?.cast_to(*ty)?,
        Expr::Like {
            expr,
            pattern,
            negated,
            insensitive,
        } => {
            let t = eval(expr, row, cols)?;
            let p = eval(pattern, row, cols)?;
            match (t, p) {
                (Value::Null, _) | (_, Value::Null) => Value::Null,
                (Value::Text(t), Value::Text(p)) => {
                    Value::Bool(like_match(&t, &p, *insensitive)? != *negated)
                }
                _ => return Err(undefined_like(DataType::Int4)),
            }
        }
        Expr::InSubquery { .. } => {
            return Err(Error::new(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "feature not supported: IN (SELECT ...) fora da execução da consulta",
            ));
        }
        Expr::InList {
            expr,
            list,
            negated,
        } => {
            let v = eval(expr, row, cols)?;
            if list.is_empty() {
                // `x IN ()` é falso, e `NOT IN ()` é verdadeiro, mesmo com x NULL.
                Value::Bool(*negated)
            } else if v.is_null() {
                Value::Null
            } else {
                let mut without_null = false;
                let mut found_any = false;
                for item in list.iter() {
                    let x = eval(item, row, cols)?;
                    if x.is_null() {
                        without_null = true;
                    } else if v.sql_cmp(&x)? == Some(Ordering::Equal) {
                        found_any = true;
                        break;
                    }
                }
                match (found_any, without_null) {
                    (true, _) => Value::Bool(!*negated),
                    (false, true) => Value::Null,
                    (false, false) => Value::Bool(*negated),
                }
            }
        }
        Expr::Call { name, args } => {
            let vals = args
                .iter()
                .map(|a| eval(a, row, cols))
                .collect::<Result<Vec<_>>>()?;
            date_call(name, &vals)?
        }
        Expr::Case { whens, default } => {
            // O tipo vem das ramificações, como no COALESCE: o valor escolhido é convertido para ele.
            let ty = static_type(expr, cols);
            let mut chosen = None;
            for (c, x) in whens {
                if passes(&eval(c, row, cols)?) {
                    chosen = Some(x);
                    break;
                }
            }
            let v = match (chosen, default) {
                (Some(x), _) => eval(x, row, cols)?,
                (None, Some(d)) => eval(d, row, cols)?,
                (None, None) => Value::Null,
            };
            match ty {
                Some(t) if !v.is_null() => v.coerce_to(t)?,
                _ => v,
            }
        }
        Expr::Coalesce(args) => {
            // O tipo do resultado vem das colunas, para que um NULL não mude o tipo do valor.
            let ty = static_type(expr, cols);
            let mut chosen = Value::Null;
            for a in args {
                let v = eval(a, row, cols)?;
                if !v.is_null() {
                    chosen = match ty {
                        Some(t) => v.coerce_to(t)?,
                        None => v,
                    };
                    break;
                }
            }
            chosen
        }
        Expr::Aggregate { .. } => {
            return Err(Error::new(
                sqlstate::GROUPING_ERROR,
                "aggregate functions are not allowed here",
            ));
        }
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
        Expr::Function(name) => return Err(undefined_function(name)),
        Expr::Param(n) => {
            return Err(Error::new("42P02", format!("there is no parameter ${n}")));
        }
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
        Expr::Arith { op, left, right } => {
            let (x, y) = (eval(left, row, cols)?, eval(right, row, cols)?);
            arith(*op, &x, &y)?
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
pub(crate) fn passes(v: &Value) -> bool {
    matches!(v, Value::Bool(true))
}
