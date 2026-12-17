use std::cmp::Ordering;
use std::collections::HashSet;

use crate::catalog::{
    ChaveEstrangeira, Column, ColumnDefault, Database, Table, TableName, agora_para, mesma_chave,
    violacao_insercao, violacao_restricao,
};
use crate::derivada;
use crate::error::{Error, Result, sqlstate};
use crate::group;
use crate::index::{IndexKey, Probe};
use crate::join;
use crate::plan::{
    Acao, AggFunc, ArithOp, CmpOp, ColumnMeta, ConflictAction, Distinct, Expr, Join, JoinKind,
    OnConflict, OrderBy, QueryResult, Select, SelectItem, Statement, for_each_expr_mut,
    for_each_root_mut, visit_mut,
};
use crate::session::{SERVER_VERSION, Session, Transaction};
use crate::types::{DataType, Value};

/// Executa um comando sobre o banco, no contexto da sessão.
/// Executa um comando na sessão. Fora de transação, escreve direto no banco compartilhado.
/// Dentro de uma transação (`BEGIN` ... `COMMIT`), roda sobre a cópia da transação.
pub fn execute(db: &mut Database, session: &mut Session, stmt: Statement) -> Result<QueryResult> {
    session.set_instante(crate::datetime::agora());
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
        let resultado = run(&mut tx.db, session, stmt);
        if resultado.is_err() {
            tx.failed = true;
        }
        session.put_transaction(tx);
        return resultado;
    }
    let escreve = escreve(&stmt);
    let resultado = run(db, session, stmt);
    if escreve && resultado.is_ok() {
        let v = db.version() + 1;
        db.set_version(v);
    }
    resultado
}

/// Comandos que alteram o banco (DDL ou DML).
fn escreve(stmt: &Statement) -> bool {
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
        Statement::Returning { stmt, .. } => escreve(stmt),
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
    let mut nova = tx.db;
    nova.set_version(db.version() + 1);
    *db = nova;
    Ok(command("COMMIT"))
}

/// Executa um comando sobre `db` (o banco da transação, ou o compartilhado). As tabelas
/// derivadas do comando somem ao fim dele.
fn run(db: &mut Database, session: &mut Session, stmt: Statement) -> Result<QueryResult> {
    let resultado = executar(db, session, stmt);
    db.limpar_derivadas();
    resultado
}

/// Materializa as derivadas e executa o comando. Sem limpar o registro: as derivadas também
/// passam por aqui, e o comando de fora ainda precisa das tabelas que já foram calculadas.
pub(crate) fn executar(
    db: &mut Database,
    session: &mut Session,
    mut stmt: Statement,
) -> Result<QueryResult> {
    derivada::materializar_stmt(&mut stmt, db, session)?;
    let stmt = preparar(stmt, db, session)?;
    match stmt {
        Statement::SetGuc { name, value } => {
            session.set_guc(&name, &value)?;
            Ok(command("SET"))
        }
        Statement::SetConfig { name, value, local } => {
            let nome = match eval(&name, &[], &[])? {
                Value::Text(s) => s,
                _ => {
                    return Err(Error::new(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "set_config: o nome do parâmetro não pode ser nulo",
                    ));
                }
            };
            let valor = eval(&value, &[], &[])?.to_text().unwrap_or_default();
            // `local` vem como booleano; NULL conta como falso. Ainda não é desfeito no fim da transação.
            let _local = matches!(eval(&local, &[], &[])?, Value::Bool(true));
            session.set_guc(&nome, &valor)?;
            // Devolve o valor como ficou guardado (o fuso vira o nome canônico).
            let novo = session.guc(&nome)?;
            Ok(QueryResult {
                columns: vec![ColumnMeta {
                    name: "set_config".to_owned(),
                    ty: DataType::Text,
                }],
                rows: vec![vec![Value::Text(novo)]],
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
            db.alter_table(&table, session.search_path(), ops, session.instante())?;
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
            "PostgreSQL {SERVER_VERSION} (mirage 0.1.0) on x86_64-pc-linux-gnu, 64-bit"
        ))),
        "current_schema" => Ok(session
            .search_path()
            .iter()
            .find(|s| db.schema(s).is_some())
            .map_or(Value::Null, |s| Value::Text(s.clone()))),
        "current_database" => Ok(Value::Text(session.database().to_owned())),
        "now" | "current_timestamp" => Ok(Value::TimestampTz(session.instante())),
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
    if let Some(forma) = derivada::estatica(stmt, db, session)?
        && let Statement::Select(s) = &forma.stmt
    {
        return derivada::metas_de(s, &forma.tabelas, db, session);
    }
    match stmt {
        Statement::Select(select) if !select.joins.is_empty() => {
            let (resolvida, juncao) = join::resolver_consulta(select, db, session)?;
            check_select(&resolvida, Some(&juncao.vista))?;
            Ok(projection(&resolvida, Some(&juncao.vista))?.0)
        }
        Statement::Select(select) => {
            let origem = match &select.from {
                Some(name) => {
                    Some(db.table_to_read(name, session.search_path(), session.database())?)
                }
                None => None,
            };
            let table = origem.as_deref();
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
            let nome = stmt.write_table().ok_or_else(sem_tabela_de_escrita)?;
            let t = db.table(nome, session.search_path())?;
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

/// INSERT. Devolve quantas linhas entraram e, se `retorno`, as próprias linhas (para RETURNING).
/// Avalia as expressões de cada linha antes de qualquer escrita. `None` marca `DEFAULT`: o valor
/// da coluna sai do padrão, se houver.
fn avaliar_linhas(rows: &[Vec<Expr>]) -> Result<Vec<Vec<Option<Value>>>> {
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
struct ContextoConflito {
    targets: Vec<usize>,
    /// Colunas do árbitro; `None` quando não há alvo (só com `DO NOTHING`).
    arbitro: Option<Vec<usize>>,
    fazer_nada: bool,
    sets: Vec<(usize, Expr)>,
    colunas: Vec<Column>,
    /// Colunas da tabela seguidas das `excluded.<coluna>`, para avaliar o `SET`.
    combinadas: Vec<Column>,
    nome_tabela: String,
    chave_filha: (String, String),
    referentes: Vec<(String, String, ChaveEstrangeira)>,
}

fn insert(
    db: &mut Database,
    session: &Session,
    table_name: &TableName,
    columns: Option<&[String]>,
    rows: Vec<Vec<Expr>>,
    conflito: Option<&OnConflict>,
    retorno: bool,
) -> Result<(usize, Vec<Vec<Value>>)> {
    let path = session.search_path();
    let rows = avaliar_linhas(&rows)?;
    if let Some(conflito) = conflito {
        return insert_com_conflito(db, session, table_name, columns, rows, conflito, retorno);
    }

    let table = db.table(table_name, path)?;
    let chave_filha = db.locate(table_name, path)?;
    let targets = insert_targets(table, columns, &rows)?;
    // Como no Postgres, o contador de `serial` avança mesmo quando o INSERT falha.
    let mut serials: Vec<Option<i64>> = table.columns.iter().map(|c| c.serial_next).collect();
    let mut built: Vec<Vec<Value>> = Vec::with_capacity(rows.len());
    // Chaves já aceitas neste mesmo comando, ainda fora do índice.
    let mut pendentes: HashSet<IndexKey> = HashSet::new();
    // Chaves únicas já aceitas neste comando, uma coleção por índice único.
    let mut pendentes_unicos: Vec<HashSet<Vec<IndexKey>>> =
        vec![HashSet::new(); table.indexes().iter().filter(|i| i.unique).count()];
    let mut failure = None;
    for values in rows {
        match build_row(table, &targets, values, &mut serials, session.instante()) {
            Ok(row) => match check_primary_key(table, &pendentes, &row) {
                Ok(key) => match check_unique_indexes(table, &pendentes_unicos, &row) {
                    Ok(chaves) => {
                        if let Err(e) = check_fks_linha(
                            db,
                            table,
                            (&chave_filha.0, &chave_filha.1),
                            &row,
                            &built,
                        ) {
                            failure = Some(e);
                            break;
                        }
                        pendentes.extend(key);
                        for (set, chave) in pendentes_unicos.iter_mut().zip(chaves) {
                            set.extend(chave);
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
    let linhas = if retorno { built.clone() } else { Vec::new() };
    target.append(built);
    Ok((n, linhas))
}

/// INSERT com `ON CONFLICT`. Aplica linha a linha sobre a própria tabela, como o Postgres. Se
/// qualquer linha falha, a tabela volta ao estado anterior; o contador de `serial` não volta.
fn insert_com_conflito(
    db: &mut Database,
    session: &Session,
    table_name: &TableName,
    columns: Option<&[String]>,
    rows: Vec<Vec<Option<Value>>>,
    conflito: &OnConflict,
    retorno: bool,
) -> Result<(usize, Vec<Vec<Value>>)> {
    let path = session.search_path();
    let ctx = {
        let table = db.table(table_name, path)?;
        let targets = insert_targets(table, columns, &rows)?;
        let (arbitro, fazer_nada, sets) = match (&conflito.target, &conflito.action) {
            (None, ConflictAction::DoUpdate(_)) => {
                return Err(Error::new(
                    sqlstate::SYNTAX_ERROR,
                    "ON CONFLICT DO UPDATE requer um alvo de conflito",
                ));
            }
            (None, ConflictAction::DoNothing) => (None, true, Vec::new()),
            (Some(nomes), acao) => {
                let idx = colunas_do_alvo(table, nomes)?;
                let sets = match acao {
                    ConflictAction::DoNothing => Vec::new(),
                    ConflictAction::DoUpdate(atribuicoes) => atribuicoes
                        .iter()
                        .map(|(c, e)| resolve_set(table, c, e))
                        .collect::<Result<Vec<_>>>()?,
                };
                (Some(idx), matches!(acao, ConflictAction::DoNothing), sets)
            }
        };
        let chave_filha = db.locate(table_name, path)?;
        let referentes = db.referencias_a(&chave_filha.0, &chave_filha.1);
        ContextoConflito {
            targets,
            arbitro,
            fazer_nada,
            sets,
            colunas: table.columns.clone(),
            combinadas: colunas_combinadas(&table.columns),
            nome_tabela: table.name.clone(),
            chave_filha,
            referentes,
        }
    };
    let original = db.table(table_name, path)?.clone();
    let mut serials: Vec<Option<i64>> = original.columns.iter().map(|c| c.serial_next).collect();
    let resultado = aplicar_com_conflito(
        db,
        table_name,
        path,
        &ctx,
        rows,
        &mut serials,
        session.instante(),
        retorno,
    );
    let alvo = db.table_mut(table_name, path)?;
    if resultado.is_err() {
        *alvo = original;
    }
    for (col, next) in alvo.columns.iter_mut().zip(serials) {
        col.serial_next = next;
    }
    resultado
}

#[allow(clippy::too_many_arguments)]
fn aplicar_com_conflito(
    db: &mut Database,
    table_name: &TableName,
    path: &[String],
    ctx: &ContextoConflito,
    rows: Vec<Vec<Option<Value>>>,
    serials: &mut [Option<i64>],
    instante: i64,
    retorno: bool,
) -> Result<(usize, Vec<Vec<Value>>)> {
    let chave = (ctx.chave_filha.0.as_str(), ctx.chave_filha.1.as_str());
    let mut n = 0;
    let mut afetadas = Vec::new();
    // Posições já inseridas ou atualizadas neste comando: tocar de novo é erro (`21000`).
    let mut tocadas: HashSet<usize> = HashSet::new();
    for valores in rows {
        let row = build_row(
            db.table(table_name, path)?,
            &ctx.targets,
            valores,
            serials,
            instante,
        )?;
        let table = db.table(table_name, path)?;
        let existente = match &ctx.arbitro {
            Some(cols) => {
                let v: Vec<Value> = cols.iter().map(|&c| row[c].clone()).collect();
                if v.iter().any(Value::is_null) {
                    None
                } else {
                    table.posicao_de(cols, &v)
                }
            }
            None => table.posicao_qualquer(&row),
        };
        match existente {
            None => {
                check_fks_linha(db, table, chave, &row, &[])?;
                check_primary_key(table, &HashSet::new(), &row)?;
                let vazios =
                    vec![HashSet::new(); table.indexes().iter().filter(|i| i.unique).count()];
                check_unique_indexes(table, &vazios, &row)?;
                let pos = table.rows().len();
                db.table_mut(table_name, path)?.append(vec![row.clone()]);
                tocadas.insert(pos);
                n += 1;
                if retorno {
                    afetadas.push(row);
                }
            }
            Some(_) if ctx.fazer_nada => {}
            Some(pos) => {
                if tocadas.contains(&pos) {
                    return Err(Error::new(
                        sqlstate::CARDINALITY_VIOLATION,
                        "ON CONFLICT DO UPDATE command cannot affect row a second time",
                    ));
                }
                let antiga = table.rows()[pos].clone();
                let nova = nova_linha(&antiga, &row, ctx)?;
                let novas = vec![(pos, nova.clone())];
                check_updated_keys(table, &novas)?;
                check_updated_unique(table, &novas)?;
                check_fks_linha(db, table, chave, &nova, &[])?;
                check_chave_pai_atualizada(db, &ctx.referentes, &antiga, &nova)?;
                db.table_mut(table_name, path)?.replace(novas);
                tocadas.insert(pos);
                n += 1;
                if retorno {
                    afetadas.push(nova);
                }
            }
        }
    }
    Ok((n, afetadas))
}

/// Linha que o `DO UPDATE SET` produz: as expressões leem a linha existente e a proposta.
fn nova_linha(antiga: &[Value], proposta: &[Value], ctx: &ContextoConflito) -> Result<Vec<Value>> {
    let mut combinada = antiga.to_vec();
    combinada.extend_from_slice(proposta);
    let mut nova = antiga.to_vec();
    for (alvo, e) in &ctx.sets {
        let v = eval(e, &combinada, &ctx.combinadas)?;
        nova[*alvo] = assign_value(&ctx.colunas[*alvo], &ctx.nome_tabela, v)?;
    }
    Ok(nova)
}

fn colunas_combinadas(colunas: &[Column]) -> Vec<Column> {
    let mut out = colunas.to_vec();
    out.extend(colunas.iter().map(|c| {
        let mut excluida = c.clone();
        excluida.name = format!("excluded.{}", c.name);
        excluida
    }));
    out
}

fn resolve_set(table: &Table, coluna: &str, e: &Expr) -> Result<(usize, Expr)> {
    let i = table.column_index(coluna).ok_or_else(|| {
        Error::new(
            sqlstate::UNDEFINED_COLUMN,
            format!(
                "column \"{coluna}\" of relation \"{}\" does not exist",
                table.name
            ),
        )
    })?;
    Ok((i, e.clone()))
}

/// Colunas do alvo de `ON CONFLICT`. Precisa casar com uma chave única, como no Postgres.
fn colunas_do_alvo(table: &Table, nomes: &[String]) -> Result<Vec<usize>> {
    let idx = nomes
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
    if !table.tem_unicidade(&idx) {
        return Err(Error::new(
            sqlstate::INVALID_COLUMN_REFERENCE,
            "there is no unique or exclusion constraint matching the ON CONFLICT specification",
        ));
    }
    Ok(idx)
}

/// Apaga as linhas que casam com o filtro. Devolve quantas foram apagadas.
/// DELETE. Devolve quantas linhas saíram e, se `retorno`, as linhas apagadas.
fn delete(
    db: &mut Database,
    session: &Session,
    table_name: &TableName,
    filter: Option<&Expr>,
    retorno: bool,
) -> Result<(usize, Vec<Vec<Value>>)> {
    let path = session.search_path();
    let table = db.table(table_name, path)?;
    check_delete(table, filter)?;
    let posicoes = matching_positions(table, filter)?;
    let n = posicoes.len();
    let linhas = if retorno {
        posicoes.iter().map(|&p| table.rows()[p].clone()).collect()
    } else {
        Vec::new()
    };
    let alvo = db.locate(table_name, path)?;
    apagar_com_fks(db, alvo, posicoes)?;
    Ok((n, linhas))
}

/// Atualiza as linhas que casam com o filtro. Em duas fases: primeiro calcula e valida tudo
/// sem tocar na tabela; só depois grava. Uma falha no meio não altera nenhuma linha.
/// UPDATE. Devolve quantas linhas mudaram e, se `retorno`, as linhas com os valores novos.
fn update(
    db: &mut Database,
    session: &Session,
    table_name: &TableName,
    assignments: &[(String, Expr)],
    filter: Option<&Expr>,
    from: Option<&Join>,
    retorno: bool,
) -> Result<(usize, Vec<Vec<Value>>)> {
    if let Some(origem) = from {
        return update_com_origem(
            db,
            session,
            table_name,
            assignments,
            filter,
            origem,
            retorno,
        );
    }
    let path = session.search_path();
    let table = db.table(table_name, path)?;

    // Checagem estática: colunas, valores e WHERE, antes de ler qualquer linha.
    let alvos = check_update(table, assignments, filter)?;

    // Fase 1: calcular as linhas novas. O contador de `serial` avança mesmo se algo falhar,
    // como no INSERT, então ele é gravado de volta nos dois casos.
    let posicoes = matching_positions(table, filter)?;
    let mut serials: Vec<Option<i64>> = table.columns.iter().map(|c| c.serial_next).collect();
    let novas = plan_updates(
        table,
        &alvos,
        assignments,
        &posicoes,
        &mut serials,
        session.instante(),
    );
    let target = db.table_mut(table_name, path)?;
    for (col, next) in target.columns.iter_mut().zip(serials) {
        col.serial_next = next;
    }
    let novas = novas?;
    aplicar_novas(db, session, table_name, novas, retorno)
}

/// `UPDATE ... FROM`. A condição e os SET são resolvidos como num SELECT com JOIN (ver
/// `select_de_update`). Cada linha alvo é combinada com a primeira linha da fonte que casa, e a
/// partir daí o cálculo e as checagens são os do UPDATE simples.
fn update_com_origem(
    db: &mut Database,
    session: &Session,
    table_name: &TableName,
    assignments: &[(String, Expr)],
    filter: Option<&Expr>,
    origem: &Join,
    retorno: bool,
) -> Result<(usize, Vec<Vec<Value>>)> {
    let path = session.search_path();
    let sel = select_de_update(table_name, assignments, filter, origem);
    let (resolvida, juncao) = crate::join::resolver_consulta(&sel, db, session)?;
    let vista = &juncao.vista;
    let cols = vista.columns.as_slice();
    let target = db.table(table_name, path)?;
    let alvos = alvos_do_update(target, assignments)?;
    let exprs: Vec<&Expr> = resolvida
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
    let join = &resolvida.joins[0];
    let on = join.on.as_ref();
    if let Some(c) = on {
        check_expr(c, Some(vista))?;
    }
    let fonte = db.table_to_read(&join.table, path, session.database())?;

    let mut serials: Vec<Option<i64>> = target.columns.iter().map(|c| c.serial_next).collect();
    let instante = session.instante();
    let novas = planejar_com_origem(
        target,
        &fonte,
        on,
        cols,
        &alvos,
        &exprs,
        &mut serials,
        instante,
    );
    let target = db.table_mut(table_name, path)?;
    for (col, next) in target.columns.iter_mut().zip(serials) {
        col.serial_next = next;
    }
    let novas = novas?;
    aplicar_novas(db, session, table_name, novas, retorno)
}

/// Primeira linha da fonte que casa com a condição, para cada linha alvo. Devolve as linhas novas
/// com a posição de cada uma.
#[allow(clippy::too_many_arguments)]
fn planejar_com_origem(
    target: &Table,
    fonte: &Table,
    on: Option<&Expr>,
    cols: &[Column],
    alvos: &[usize],
    exprs: &[&Expr],
    serials: &mut [Option<i64>],
    instante: i64,
) -> Result<Vec<(usize, Vec<Value>)>> {
    let mut novas = Vec::new();
    let mut junta: Vec<Value> = Vec::new();
    for (p, antiga) in target.rows().iter().enumerate() {
        let mut casou = false;
        for dir in fonte.rows() {
            junta.clear();
            junta.extend_from_slice(antiga);
            junta.extend_from_slice(dir);
            let ok = match on {
                None => true,
                Some(c) => passes(&eval(c, &junta, cols)?),
            };
            if ok {
                casou = true;
                break;
            }
        }
        if !casou {
            continue;
        }
        let mut nova = antiga.clone();
        for (alvo, e) in alvos.iter().zip(exprs) {
            let col = &target.columns[*alvo];
            let v = match e {
                Expr::Default => column_default(col, &mut serials[*alvo], instante)?,
                outra => eval(outra, &junta, cols)?,
            };
            nova[*alvo] = assign_value(col, &target.name, v)?;
        }
        novas.push((p, nova));
    }
    Ok(novas)
}

/// SELECT equivalente ao UPDATE ... FROM: a tabela alvo juntada à fonte pela condição, com cada
/// atribuição como item da projeção. Serve para resolver nomes com a mesma regra do JOIN.
pub(crate) fn select_de_update(
    table_name: &TableName,
    assignments: &[(String, Expr)],
    filter: Option<&Expr>,
    origem: &Join,
) -> Select {
    Select {
        from: Some(table_name.clone()),
        from_alias: None,
        from_sub: None,
        joins: vec![Join {
            kind: JoinKind::Inner,
            table: origem.table.clone(),
            alias: origem.alias.clone(),
            on: filter.cloned(),
            sub: origem.sub.clone(),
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
fn alvos_do_update(table: &Table, assignments: &[(String, Expr)]) -> Result<Vec<usize>> {
    assignments
        .iter()
        .map(|(nome, _)| {
            table.column_index(nome).ok_or_else(|| {
                Error::new(
                    sqlstate::UNDEFINED_COLUMN,
                    format!(
                        "column \"{nome}\" of relation \"{}\" does not exist",
                        table.name
                    ),
                )
            })
        })
        .collect()
}

/// Fase 2 do UPDATE, igual para as duas formas: confere chaves e referências, depois grava.
fn aplicar_novas(
    db: &mut Database,
    session: &Session,
    table_name: &TableName,
    novas: Vec<(usize, Vec<Value>)>,
    retorno: bool,
) -> Result<(usize, Vec<Vec<Value>>)> {
    let path = session.search_path();
    // Fase 2: a chave é conferida ao fim do comando. Uma chave nova só conflita com linha que
    // não está sendo atualizada, ou com outra linha atualizada para a mesma chave.
    let target = db.table(table_name, path)?;
    check_updated_keys(target, &novas)?;
    check_updated_unique(target, &novas)?;
    let chave_filha = db.locate(table_name, path)?;
    // Quem aponta para esta tabela não muda por linha: calcula uma vez por comando.
    let referentes = db.referencias_a(&chave_filha.0, &chave_filha.1);
    for (pos, row) in &novas {
        check_fks_linha(db, target, (&chave_filha.0, &chave_filha.1), row, &[])?;
        check_chave_pai_atualizada(db, &referentes, &target.rows()[*pos], row)?;
    }
    let n = novas.len();
    let linhas = if retorno {
        novas.iter().map(|(_, row)| row.clone()).collect()
    } else {
        Vec::new()
    };
    db.table_mut(table_name, path)?.replace(novas);
    Ok((n, linhas))
}

/// Calcula as linhas novas. Todas as expressões de SET leem a linha antiga.
fn plan_updates(
    table: &Table,
    alvos: &[usize],
    assignments: &[(String, Expr)],
    posicoes: &[usize],
    serials: &mut [Option<i64>],
    instante: i64,
) -> Result<Vec<(usize, Vec<Value>)>> {
    let cols = table.columns.as_slice();
    let mut novas = Vec::with_capacity(posicoes.len());
    for &p in posicoes {
        let antiga = &table.rows()[p];
        let mut nova = antiga.clone();
        for (alvo, (_, e)) in alvos.iter().zip(assignments) {
            let col = &table.columns[*alvo];
            let v = match e {
                Expr::Default => column_default(col, &mut serials[*alvo], instante)?,
                outra => eval(outra, antiga, cols)?,
            };
            nova[*alvo] = assign_value(col, &table.name, v)?;
        }
        novas.push((p, nova));
    }
    Ok(novas)
}

/// Chave primária depois do UPDATE: duas linhas com a mesma chave nova dão 23505, e uma chave
/// nova que já existe em outra linha, que não está sendo atualizada, também.
fn check_updated_keys(table: &Table, novas: &[(usize, Vec<Value>)]) -> Result<()> {
    let Some(col) = table.pk_column() else {
        return Ok(());
    };
    let atualizadas: HashSet<usize> = novas.iter().map(|(p, _)| *p).collect();
    let mut chaves = HashSet::new();
    for (_, row) in novas {
        let Some(key) = IndexKey::stored(&row[col]) else {
            continue;
        };
        let ocupada_fora = table
            .pk_lookup(&key)
            .is_some_and(|q| !atualizadas.contains(&q));
        if ocupada_fora || !chaves.insert(key) {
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
fn check_updated_unique(table: &Table, novas: &[(usize, Vec<Value>)]) -> Result<()> {
    let atualizadas: HashSet<usize> = novas.iter().map(|(p, _)| *p).collect();
    for idx in table.indexes().iter().filter(|i| i.unique) {
        let mut chaves = HashSet::new();
        for (_, row) in novas {
            let Some(key) = idx.key_of(row) else {
                continue;
            };
            let ocupada_fora = idx.holds(&key).is_some_and(|q| !atualizadas.contains(&q));
            if ocupada_fora || !chaves.insert(key) {
                return Err(unique_violation(&idx.name));
            }
        }
    }
    Ok(())
}

fn unique_violation(nome: &str) -> Error {
    Error::new(
        sqlstate::UNIQUE_VIOLATION,
        format!("duplicate key value violates unique constraint \"{nome}\""),
    )
}

/// Chaves únicas da linha, uma por índice único (`None` quando a linha tem NULL). Falha se a
/// chave já existe na tabela ou entre as linhas anteriores do mesmo comando (`pendentes`).
fn check_unique_indexes(
    table: &Table,
    pendentes: &[HashSet<Vec<IndexKey>>],
    row: &[Value],
) -> Result<Vec<Option<Vec<IndexKey>>>> {
    let mut chaves = Vec::with_capacity(pendentes.len());
    for (idx, pend) in table.indexes().iter().filter(|i| i.unique).zip(pendentes) {
        let chave = idx.key_of(row);
        if let Some(k) = &chave
            && (idx.holds(k).is_some() || pend.contains(k))
        {
            return Err(unique_violation(&idx.name));
        }
        chaves.push(chave);
    }
    Ok(chaves)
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
    let alvos = alvos_do_update(table, assignments)?;
    for (_, e) in assignments {
        if !matches!(e, Expr::Default) {
            check_expr(e, Some(table))?;
        }
    }
    check_delete(table, filter)?;
    Ok(alvos)
}

fn sem_tabela_de_escrita() -> Error {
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
    let nome = stmt
        .write_table()
        .cloned()
        .ok_or_else(sem_tabela_de_escrita)?;
    let (tag, linhas) = match stmt {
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
        _ => return Err(sem_tabela_de_escrita()),
    };
    let table = db.table(&nome, session.search_path())?;
    let (metas, exprs) = projection_of(items, Some(table))?;
    let mut rows = Vec::with_capacity(linhas.len());
    for row in &linhas {
        let mut out = Vec::with_capacity(exprs.len());
        for e in &exprs {
            out.push(eval(e, row, &table.columns)?);
        }
        rows.push(out);
    }
    Ok(QueryResult {
        columns: metas,
        rows,
        command_tag: tag,
    })
}

/// Posições das linhas que passam no filtro, em ordem. Usa o índice quando ele responde.
fn matching_positions(table: &Table, filter: Option<&Expr>) -> Result<Vec<usize>> {
    let cols = table.columns.as_slice();
    let candidatas = candidates(table, filter).unwrap_or_else(|| (0..table.rows().len()).collect());
    let mut out = Vec::new();
    for p in candidatas {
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
    instante: i64,
) -> Result<Vec<Value>> {
    let mut given: Vec<Option<Value>> = vec![None; table.columns.len()];
    for (target, value) in targets.iter().zip(values) {
        given[*target] = value;
    }
    let mut row = Vec::with_capacity(table.columns.len());
    for (i, (col, value)) in table.columns.iter().zip(given).enumerate() {
        let value = match value {
            Some(v) => v,
            None => column_default(col, &mut serials[i], instante)?,
        };
        row.push(assign_value(col, &table.name, value)?);
    }
    Ok(row)
}

/// Valor de uma coluna sem valor explícito: o próximo `serial`, o padrão, ou NULL.
fn column_default(col: &Column, serial: &mut Option<i64>, instante: i64) -> Result<Value> {
    match serial {
        // Como antes: o contador avança mesmo se a coerção falhar.
        Some(next) => {
            let v = *next;
            *next += 1;
            Value::Int8(v).coerce_to(col.ty)
        }
        None => match &col.default {
            None => Ok(Value::Null),
            Some(ColumnDefault::Valor(v)) => Ok(v.clone()),
            Some(ColumnDefault::Agora) => agora_para(col.ty, instante),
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
    let origem = match &select.from {
        Some(name) => Some(db.table_to_read(name, session.search_path(), session.database())?),
        None => None,
    };
    let table = origem.as_deref();
    let empty_cols: &[Column] = &[];
    let cols = table.map_or(empty_cols, |t| t.columns.as_slice());

    // Checagem estática: erros de coluna e de tipo aparecem mesmo sem linhas.
    check_select(select, table)?;

    // Sem FROM, a consulta age sobre uma única linha vazia (como `SELECT 1`).
    let unit_row: Vec<Vec<Value>> = vec![Vec::new()];
    let source: Vec<&Vec<Value>> = match table {
        Some(t) => match candidates(t, select.filter.as_ref()) {
            Some(posicoes) => posicoes.into_iter().map(|p| &t.rows()[p]).collect(),
            None => t.rows().iter().collect(),
        },
        None => unit_row.iter().collect(),
    };

    // 1. Filtro (WHERE).
    let selected = filtrar(select, source, cols)?;
    concluir(select, table, cols, selected)
}

/// SELECT com JOIN: resolve os nomes, junta as linhas e segue pelo caminho comum.
fn select_join_rows(db: &Database, session: &Session, select: &Select) -> Result<QueryResult> {
    let (resolvida, juncao) = join::resolver_consulta(select, db, session)?;
    check_select(&resolvida, Some(&juncao.vista))?;
    // Predicados de uma só fonte filtram a fonte antes do join; o resto fica no WHERE.
    let (pre, resto) = join::empurrar_filtro(&resolvida, &juncao);
    let linhas = join::linhas_juntadas(&resolvida, &juncao, db, session, &pre)?;
    let mut resolvida = resolvida;
    resolvida.filter = resto;
    let cols = juncao.vista.columns.as_slice();
    let selected = filtrar(&resolvida, linhas.iter().collect(), cols)?;
    concluir(&resolvida, Some(&juncao.vista), cols, selected)
}

/// WHERE: mantém as linhas cuja condição é verdadeira, na ordem recebida.
fn filtrar<'a>(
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
fn concluir(
    select: &Select,
    table: Option<&Table>,
    cols: &[Column],
    mut selected: Vec<&Vec<Value>>,
) -> Result<QueryResult> {
    // Agregação, GROUP BY, HAVING e DISTINCT têm caminho próprio.
    if is_aggregate_query(select) || select.distinct.is_some() {
        let (metas, exprs) = projection(select, table)?;
        return if is_aggregate_query(select) {
            group::concluir_agrupado(select, table, metas, exprs, cols, selected)
        } else {
            group::concluir_linhas(select, metas, exprs, cols, selected)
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
fn preparar(stmt: Statement, db: &Database, session: &Session) -> Result<Statement> {
    let stmt = join::resolver_stmt(stmt, db, session)?;
    let mut stmt = resolve_functions(stmt, db, session)?;
    aplicar_fuso(&mut stmt, session.fuso());
    let mut erro = None;
    for_each_expr_mut(&mut stmt, &mut |top| {
        visit_mut(top, &mut |e| {
            if erro.is_none()
                && let Err(err) = materializar_in(e, db, session)
            {
                erro = Some(err);
            }
        });
    });
    match erro {
        Some(err) => Err(err),
        None => Ok(stmt),
    }
}

/// Acrescenta o fuso da sessão como terceiro argumento de `date_part` e `date_trunc`. A
/// avaliação não vê a sessão, então o fuso vai no próprio plano.
fn aplicar_fuso(stmt: &mut Statement, fuso: chrono_tz::Tz) {
    match stmt {
        Statement::Select(s) => fuso_em_select(s, fuso),
        Statement::Returning {
            stmt: interno,
            items,
        } => {
            aplicar_fuso(interno, fuso);
            for item in items {
                if let SelectItem::Expr { expr, .. } = item {
                    fuso_em_expr(expr, fuso);
                }
            }
        }
        outro => for_each_expr_mut(outro, &mut |e| fuso_em_expr(e, fuso)),
    }
}

fn fuso_em_select(s: &mut Select, fuso: chrono_tz::Tz) {
    for_each_root_mut(s, &mut |e| fuso_em_expr(e, fuso));
}

fn fuso_em_expr(e: &mut Expr, fuso: chrono_tz::Tz) {
    visit_mut(e, &mut |n| match n {
        Expr::Call { name, args }
            if matches!(&**name, "date_part" | "date_trunc") && args.len() == 2 =>
        {
            let mut novos: Vec<Expr> = args.to_vec();
            novos.push(Expr::Literal(Value::Text(fuso.name().to_owned())));
            *args = novos.into_boxed_slice();
        }
        Expr::InSubquery { select, .. } => fuso_em_select(select, fuso),
        _ => {}
    });
}

/// `expr [NOT] IN (SELECT ...)` vira `InList`, com os valores da subconsulta, que roda uma vez
/// (não é correlacionada).
fn materializar_in(e: &mut Expr, db: &Database, session: &Session) -> Result<()> {
    let Expr::InSubquery {
        expr,
        select,
        negated,
    } = e
    else {
        return Ok(());
    };
    let Statement::Select(sub) = preparar(Statement::Select(select.clone()), db, session)? else {
        return Err(Error::new(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "feature not supported: subconsulta de IN",
        ));
    };
    let resultado = select_rows(db, session, &sub)?;
    if resultado.columns.len() != 1 {
        return Err(Error::new(
            sqlstate::SYNTAX_ERROR,
            "subquery has too many columns",
        ));
    }
    let lista: Box<[Expr]> = resultado
        .rows
        .into_iter()
        .map(|linha| Expr::Literal(linha.into_iter().next().unwrap_or(Value::Null)))
        .collect();
    *e = Expr::InList {
        expr: expr.clone(),
        list: lista,
        negated: *negated,
    };
    Ok(())
}

/// Posições das linhas que podem casar com o filtro, pelo índice da chave primária.
/// `None` quer dizer varredura completa. O filtro inteiro é avaliado depois sobre essas linhas,
/// então o resultado é o mesmo da varredura.
fn candidates(table: &Table, filter: Option<&Expr>) -> Option<Vec<usize>> {
    let probe = chave_do_filtro(table, filter?)?;
    match probe {
        Probe::Varrer => None,
        Probe::Nenhuma => Some(Vec::new()),
        Probe::Key(key) => Some(table.pk_lookup(&key).into_iter().collect()),
    }
}

/// Procura `chave = valor` no filtro, direto ou dentro de um `AND`. Só a coluna da chave conta.
fn chave_do_filtro(table: &Table, filter: &Expr) -> Option<Probe> {
    match filter {
        Expr::And(a, b) => chave_do_filtro(table, a).or_else(|| chave_do_filtro(table, b)),
        Expr::Compare {
            op: CmpOp::Eq,
            left,
            right,
        } => {
            let pk = table.pk_column()?;
            let nome = &table.columns[pk].name;
            let valor = match (left.as_ref(), right.as_ref()) {
                (Expr::Column(c), Expr::Literal(v)) | (Expr::Literal(v), Expr::Column(c))
                    if c == nome =>
                {
                    v
                }
                _ => return None,
            };
            Some(IndexKey::probe(valor, table.columns[pk].ty))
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
    if let Some(Distinct::Em(es)) = &select.distinct {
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
            let mut tipo: Option<DataType> = None;
            let mut resultados: Vec<&Expr> = Vec::with_capacity(whens.len() + 1);
            for (c, x) in whens {
                check_expr(c, table)?;
                resultados.push(x);
            }
            resultados.extend(default.as_deref());
            for x in resultados {
                if let Some(t) = check_expr(x, table)? {
                    tipo = Some(match tipo {
                        None => t,
                        Some(atual) => common_type(atual, t).ok_or_else(|| {
                            Error::new(
                                sqlstate::DATATYPE_MISMATCH,
                                format!(
                                    "CASE types {} and {} cannot be matched",
                                    atual.name(),
                                    t.name()
                                ),
                            )
                        })?,
                    });
                }
            }
            tipo
        }
        Expr::Coalesce(args) => {
            let mut tipo: Option<DataType> = None;
            for a in args {
                if let Some(t) = check_expr(a, table)? {
                    tipo = Some(match tipo {
                        None => t,
                        Some(atual) => common_type(atual, t).ok_or_else(|| {
                            Error::new(
                                sqlstate::DATATYPE_MISMATCH,
                                format!(
                                    "COALESCE types {} and {} cannot be matched",
                                    atual.name(),
                                    t.name()
                                ),
                            )
                        })?,
                    });
                }
            }
            tipo
        }
    })
}

fn undefined_like(t: DataType) -> Error {
    Error::new(
        sqlstate::UNDEFINED_FUNCTION,
        format!("operator does not exist: {} ~~ text", t.name()),
    )
}

/// Tipo comum de duas expressões de `coalesce`: o mesmo tipo, inteiros juntos viram `int8`,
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
fn like_match(texto: &str, padrao: &str, sem_caso: bool) -> Result<bool> {
    #[derive(Clone, Copy)]
    enum Tok {
        Qualquer,
        Um,
        Letra(char),
        /// Barra invertida no fim do padrão: erro, mas só quando o casamento chega até ela,
        /// como no Postgres (`'Ana' LIKE 'abc\\'` dá falso).
        Erro,
    }
    let (texto, padrao) = if sem_caso {
        (texto.to_lowercase(), padrao.to_lowercase())
    } else {
        (texto.to_owned(), padrao.to_owned())
    };
    let mut tokens = Vec::new();
    let mut it = padrao.chars();
    while let Some(c) = it.next() {
        tokens.push(match c {
            '%' => Tok::Qualquer,
            '_' => Tok::Um,
            '\\' => match it.next() {
                Some(x) => Tok::Letra(x),
                None => Tok::Erro,
            },
            x => Tok::Letra(x),
        });
    }
    let t: Vec<char> = texto.chars().collect();
    let (mut i, mut j) = (0usize, 0usize);
    // Último `%` visto e a posição do texto em que ele começou a casar.
    let mut estrela: Option<(usize, usize)> = None;
    let erro = || {
        Error::new(
            sqlstate::INVALID_ESCAPE_SEQUENCE,
            "LIKE pattern must not end with escape character",
        )
    };
    while i < t.len() {
        match tokens.get(j) {
            Some(Tok::Erro) => return Err(erro()),
            Some(Tok::Qualquer) => {
                estrela = Some((j, i));
                j += 1;
            }
            Some(Tok::Um) => {
                i += 1;
                j += 1;
            }
            Some(Tok::Letra(c)) if *c == t[i] => {
                i += 1;
                j += 1;
            }
            _ => match estrela {
                Some((ej, ei)) => {
                    j = ej + 1;
                    i = ei + 1;
                    estrela = Some((ej, ei + 1));
                }
                None => return Ok(false),
            },
        }
    }
    Ok(tokens[j..].iter().all(|t| matches!(t, Tok::Qualquer)))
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
    let tipos = args
        .iter()
        .map(|a| check_expr(a, table))
        .collect::<Result<Vec<_>>>()?;
    let texto = |t: &Option<DataType>| matches!(t, None | Some(DataType::Text));
    let data = |t: &Option<DataType>| {
        matches!(t, None | Some(DataType::Timestamp | DataType::TimestampTz))
    };
    // O terceiro argumento, o fuso, é acrescentado depois (ver `aplicar_fuso`).
    match (name, tipos.as_slice()) {
        ("date_part", [f, d] | [f, d, _]) if texto(f) && data(d) => Ok(Some(DataType::Float8)),
        ("date_trunc", [f, d] | [f, d, _]) if texto(f) && data(d) => Ok(*d),
        _ => {
            let lista: Vec<&str> = tipos.iter().map(|t| type_label(*t)).collect();
            Err(Error::new(
                sqlstate::UNDEFINED_FUNCTION,
                format!("function {name}({}) does not exist", lista.join(", ")),
            ))
        }
    }
}

/// `date_part` e `date_trunc` sobre um valor. NULL em qualquer argumento dá NULL.
fn chamada_de_data(name: &str, vals: &[Value]) -> Result<Value> {
    let indefinida = || {
        Error::new(
            sqlstate::UNDEFINED_FUNCTION,
            format!("function {name} does not exist"),
        )
    };
    // Terceiro argumento, quando presente, é o fuso da sessão (ver `aplicar_fuso`).
    let (campo, origem, fuso_arg) = match vals {
        [c, o] => (c, o, None),
        [c, o, f] => (c, o, Some(f)),
        _ => return Err(indefinida()),
    };
    if campo.is_null() || origem.is_null() {
        return Ok(Value::Null);
    }
    let Value::Text(unidade) = campo else {
        return Err(indefinida());
    };
    let unidade = unidade.to_ascii_lowercase();
    let fuso = match fuso_arg {
        Some(Value::Text(nome)) => crate::datetime::fuso_por_nome(nome).unwrap_or(chrono_tz::UTC),
        _ => chrono_tz::UTC,
    };
    let (us_utc, tipo, com_fuso) = match origem {
        Value::Timestamp(us) => (*us, "timestamp without time zone", false),
        Value::TimestampTz(us) => (*us, "timestamp with time zone", true),
        _ => return Err(indefinida()),
    };
    // Campos e truncamento são calculados no horário local do fuso, como no PostgreSQL. `epoch`
    // é o instante em si, sem o fuso.
    let us = if com_fuso && unidade != "epoch" {
        us_utc + crate::datetime::deslocamento_us(fuso, us_utc)
    } else {
        us_utc
    };
    let nao_reconhecida = || {
        Error::new(
            sqlstate::INVALID_PARAMETER_VALUE,
            format!("unit \"{unidade}\" not recognized for type {tipo}"),
        )
    };
    match name {
        "date_part" => crate::datetime::parte(&unidade, us)
            .map(Value::Float8)
            .ok_or_else(nao_reconhecida),
        "date_trunc" => crate::datetime::truncar(&unidade, us)
            .map(|v| {
                if com_fuso {
                    Value::TimestampTz(crate::datetime::de_local(v, fuso))
                } else {
                    Value::Timestamp(v)
                }
            })
            .ok_or_else(nao_reconhecida),
        _ => Err(indefinida()),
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
    let agregado = |e: &Expr| matches!(e, Expr::Aggregate { .. });
    !select.group_by.is_empty()
        || select.having.is_some()
        || select.projection.iter().any(|item| match item {
            SelectItem::Expr { expr, .. } => any_node(expr, &agregado),
            SelectItem::Wildcard | SelectItem::QualifiedWildcard(_) => false,
        })
        || select.order_by.iter().any(|o| any_node(&o.expr, &agregado))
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
    let mut valores = Vec::with_capacity(rows.len());
    for row in rows {
        let v = eval(arg, row, cols)?;
        if !v.is_null() {
            valores.push(v);
        }
    }
    match func {
        AggFunc::Count => Ok(Value::Int8(valores.len() as i64)),
        AggFunc::Max | AggFunc::Min => {
            let mut melhor: Option<Value> = None;
            for v in valores {
                melhor = Some(match melhor {
                    None => v,
                    Some(atual) => {
                        let troca = match atual.sql_cmp(&v)? {
                            Some(Ordering::Less) => func == AggFunc::Max,
                            Some(Ordering::Greater) => func == AggFunc::Min,
                            _ => false,
                        };
                        if troca { v } else { atual }
                    }
                });
            }
            Ok(melhor.unwrap_or(Value::Null))
        }
        AggFunc::Sum => {
            if valores.is_empty() {
                return Ok(Value::Null);
            }
            if valores.iter().any(|v| matches!(v, Value::Float8(_))) {
                let total: f64 = valores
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
            if valores.iter().any(|v| matches!(v, Value::Int8(_))) {
                let total: i128 = valores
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
            for v in &valores {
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
    let inteiro = |v: &Value| match v {
        Value::Int4(n) => Some(i64::from(*n)),
        Value::Int8(n) => Some(*n),
        _ => None,
    };
    if let (Some(a), Some(b)) = (inteiro(x), inteiro(y)) {
        let grande = matches!(x, Value::Int8(_)) || matches!(y, Value::Int8(_));
        let r = match op {
            ArithOp::Add => a.checked_add(b),
            ArithOp::Sub => a.checked_sub(b),
        };
        let estouro = |tipo: &str| {
            Error::new(
                sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
                format!("{tipo} out of range"),
            )
        };
        return match (r, grande) {
            (Some(r), true) => Ok(Value::Int8(r)),
            (Some(r), false) => i32::try_from(r)
                .map(Value::Int4)
                .map_err(|_| estouro("integer")),
            (None, _) => Err(estouro("bigint")),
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
/// não são conferidos). `pendentes` são as linhas já aceitas no mesmo INSERT.
fn check_fks_linha(
    db: &Database,
    filha: &Table,
    (fs, ft): (&str, &str),
    linha: &[Value],
    pendentes: &[Vec<Value>],
) -> Result<()> {
    for fk in filha.fks() {
        let valores: Vec<Value> = fk.colunas.iter().map(|&c| linha[c].clone()).collect();
        if valores.iter().any(Value::is_null) {
            continue;
        }
        let existe = if fk.pai_schema == fs && fk.pai_tabela == ft {
            // A própria linha conta: auto-referência (`pai` aponta para `id` da mesma linha).
            let na_propria_linha = fk
                .colunas_pai
                .iter()
                .zip(&valores)
                .all(|(c, v)| mesma_chave(&linha[*c], v));
            na_propria_linha
                || filha.contem(&fk.colunas_pai, &valores)
                || pendentes.iter().any(|r| {
                    fk.colunas_pai
                        .iter()
                        .zip(&valores)
                        .all(|(c, v)| mesma_chave(&r[*c], v))
                })
        } else {
            db.tabela_em(&fk.pai_schema, &fk.pai_tabela)
                .is_some_and(|pai| pai.contem(&fk.colunas_pai, &valores))
        };
        if !existe {
            return Err(violacao_insercao(&filha.name, &fk.nome));
        }
    }
    Ok(())
}

/// UPDATE que muda a chave de uma linha pai: se alguma filha ainda aponta para a chave antiga,
/// é erro (`NO ACTION`/`RESTRICT`).
fn check_chave_pai_atualizada(
    db: &Database,
    referentes: &[(String, String, ChaveEstrangeira)],
    antiga: &[Value],
    nova: &[Value],
) -> Result<()> {
    for (cs, ct, fk) in referentes {
        let velha: Vec<Value> = fk.colunas_pai.iter().map(|&c| antiga[c].clone()).collect();
        let nova_chave: Vec<Value> = fk.colunas_pai.iter().map(|&c| nova[c].clone()).collect();
        if velha.iter().any(Value::is_null) || velha == nova_chave {
            continue;
        }
        let Some(filha) = db.tabela_em(cs, ct) else {
            continue;
        };
        if filha.contem(&fk.colunas, &velha) {
            return Err(violacao_restricao(&fk.pai_tabela, &fk.nome, ct));
        }
    }
    Ok(())
}

/// DELETE com chaves estrangeiras. Calcula tudo antes de gravar: quem aponta para as linhas
/// apagadas pode ter `NO ACTION` (erro), `CASCADE` (apaga junto, em cadeia) ou `SET NULL`.
fn apagar_com_fks(db: &mut Database, alvo: (String, String), posicoes: Vec<usize>) -> Result<()> {
    use std::collections::{BTreeMap, BTreeSet};
    let mut apagar: BTreeMap<(String, String), BTreeSet<usize>> = BTreeMap::new();
    let mut nulos: BTreeMap<(String, String), BTreeMap<usize, Vec<usize>>> = BTreeMap::new();
    let mut restritos: Vec<(String, String, usize, String, String)> = Vec::new();
    apagar
        .entry(alvo.clone())
        .or_default()
        .extend(posicoes.iter().copied());
    let mut fila: Vec<((String, String), Vec<usize>)> = vec![(alvo, posicoes)];
    while let Some(((s, t), pos)) = fila.pop() {
        let pai = db
            .tabela_em(&s, &t)
            .expect("tabela localizada antes do DELETE");
        for (cs, ct, fk) in db.referencias_a(&s, &t) {
            let Some(filha) = db.tabela_em(&cs, &ct) else {
                continue;
            };
            // Chaves das linhas apagadas, como chaves indexáveis (Value não é Hash).
            let chaves: HashSet<Vec<IndexKey>> = pos
                .iter()
                .filter_map(|&p| {
                    fk.colunas_pai
                        .iter()
                        .map(|&c| IndexKey::stored(&pai.rows()[p][c]))
                        .collect()
                })
                .collect();
            for (pf, row) in filha.rows().iter().enumerate() {
                let chave: Option<Vec<IndexKey>> = fk
                    .colunas
                    .iter()
                    .map(|&c| IndexKey::stored(&row[c]))
                    .collect();
                let Some(chave) = chave else {
                    continue;
                };
                if !chaves.contains(&chave) {
                    continue;
                }
                let chave_filha = (cs.clone(), ct.clone());
                match fk.ao_apagar {
                    Acao::SemAcao => {
                        restritos.push((cs.clone(), ct.clone(), pf, fk.nome.clone(), t.clone()))
                    }
                    Acao::Cascata => {
                        if apagar.entry(chave_filha.clone()).or_default().insert(pf) {
                            fila.push((chave_filha, vec![pf]));
                        }
                    }
                    Acao::NulSetado => nulos
                        .entry(chave_filha)
                        .or_default()
                        .entry(pf)
                        .or_default()
                        .extend(fk.colunas.iter().copied()),
                }
            }
        }
    }

    // NO ACTION: só conta se a filha não sai junto nesta mesma operação.
    for (cs, ct, pf, nome, pai_t) in &restritos {
        let sai = apagar
            .get(&(cs.clone(), ct.clone()))
            .is_some_and(|s| s.contains(pf));
        if !sai {
            return Err(violacao_restricao(pai_t, nome, ct));
        }
    }

    // Conferido tudo: primeiro os nulos (as posições ainda são as originais), depois os apagados.
    for ((s, t), linhas) in &nulos {
        let apagadas = apagar.get(&(s.clone(), t.clone()));
        let tabela = db.tabela_em(s, t).expect("filha localizada");
        let mut novas = Vec::new();
        for (&pos, cols) in linhas {
            if apagadas.is_some_and(|a| a.contains(&pos)) {
                continue;
            }
            let mut row = tabela.rows()[pos].clone();
            for &c in cols {
                if tabela.columns[c].not_null {
                    return Err(Error::new(
                        sqlstate::NOT_NULL_VIOLATION,
                        format!(
                            "null value in column \"{}\" of relation \"{t}\" violates not-null constraint",
                            tabela.columns[c].name
                        ),
                    ));
                }
                row[c] = Value::Null;
            }
            novas.push((pos, row));
        }
        if !novas.is_empty() {
            db.tabela_em_mut(s, t)
                .expect("filha localizada")
                .replace(novas);
        }
    }
    for ((s, t), set) in apagar {
        let posicoes: Vec<usize> = set.into_iter().collect();
        db.tabela_em_mut(&s, &t)
            .expect("tabela localizada")
            .delete(&posicoes);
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
        from: Some(origem),
    } = &*stmt
    {
        let sel = select_de_update(table, assignments, filter.as_ref(), origem);
        let (resolvida, juncao) = join::resolver_consulta(&sel, db, session)?;
        let Some(mut condicao) = resolvida.joins[0].on.clone() else {
            return Ok(());
        };
        ajustar_arvore(&mut condicao, Some(&juncao.vista))?;
        if let Statement::Update { filter, .. } = stmt {
            *filter = Some(condicao);
        }
        return Ok(());
    }
    let nome = match &*stmt {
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
            Some(join::resolver_consulta(s, db, session)?.1.vista)
        }
        _ => None,
    };
    let table = match &vista {
        Some(v) => Some(v),
        None => nome.and_then(|n| db.table(&n, session.search_path()).ok()),
    };
    let mut failure = None;
    for_each_expr_mut(stmt, &mut |top| {
        ajustar_no_no(top, table, &mut failure);
    });
    failure.map_or(Ok(()), Err)
}

/// Ajusta os literais de texto de uma árvore contra as colunas de `table`.
fn ajustar_arvore(e: &mut Expr, table: Option<&Table>) -> Result<()> {
    let mut failure = None;
    ajustar_no_no(e, table, &mut failure);
    failure.map_or(Ok(()), Err)
}

fn ajustar_no_no(top: &mut Expr, table: Option<&Table>, failure: &mut Option<Error>) {
    visit_mut(top, &mut |node| match node {
        Expr::Compare { left, right, .. } => {
            ajustar_literal(left, right, table, failure);
            ajustar_literal(right, left, table, failure);
        }
        Expr::InList { expr, list, .. } => {
            for item in list.iter_mut() {
                ajustar_literal(item, expr, table, failure);
                ajustar_literal(expr, item, table, failure);
            }
        }
        _ => {}
    });
}

/// Se `lit` é texto e `outro` tem tipo conhecido (coluna ou literal) que não é texto,
/// converte `lit` para esse tipo.
fn ajustar_literal(
    lit: &mut Expr,
    outro: &Expr,
    table: Option<&Table>,
    failure: &mut Option<Error>,
) {
    let Expr::Literal(Value::Text(texto)) = lit else {
        return;
    };
    let ty = match outro {
        Expr::Column(coluna) => table.and_then(|t| t.column_index(coluna).map(|i| t.columns[i].ty)),
        Expr::Literal(v) => v.data_type(),
        _ => None,
    };
    let Some(ty) = ty.filter(|t| *t != DataType::Text) else {
        return;
    };
    match Value::from_text(ty, texto.as_str()) {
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
            Some((tabela, _)) => Error::new(
                sqlstate::UNDEFINED_TABLE,
                format!("missing FROM-clause entry for table \"{tabela}\""),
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
                let mut sem_nulo = false;
                let mut achou = false;
                for item in list.iter() {
                    let x = eval(item, row, cols)?;
                    if x.is_null() {
                        sem_nulo = true;
                    } else if v.sql_cmp(&x)? == Some(Ordering::Equal) {
                        achou = true;
                        break;
                    }
                }
                match (achou, sem_nulo) {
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
            chamada_de_data(name, &vals)?
        }
        Expr::Case { whens, default } => {
            // O tipo vem das ramificações, como no COALESCE: o valor escolhido é convertido para ele.
            let tipo = static_type(expr, cols);
            let mut escolhido = None;
            for (c, x) in whens {
                if passes(&eval(c, row, cols)?) {
                    escolhido = Some(x);
                    break;
                }
            }
            let v = match (escolhido, default) {
                (Some(x), _) => eval(x, row, cols)?,
                (None, Some(d)) => eval(d, row, cols)?,
                (None, None) => Value::Null,
            };
            match tipo {
                Some(t) if !v.is_null() => v.coerce_to(t)?,
                _ => v,
            }
        }
        Expr::Coalesce(args) => {
            // O tipo do resultado vem das colunas, para que um NULL não mude o tipo do valor.
            let tipo = static_type(expr, cols);
            let mut escolhido = Value::Null;
            for a in args {
                let v = eval(a, row, cols)?;
                if !v.is_null() {
                    escolhido = match tipo {
                        Some(t) => v.coerce_to(t)?,
                        None => v,
                    };
                    break;
                }
            }
            escolhido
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
