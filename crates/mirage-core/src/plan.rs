//! Plano lógico: a forma normalizada dos comandos que o executor entende.
//! Não contém nada de SQL textual; quem traduz é o `mirage-sql`.

use crate::catalog::{Column, TableName};
use crate::types::{DataType, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CmpOp {
    Eq,
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    /// Referência a coluna, já normalizada (identificadores sem aspas em minúsculas).
    Column(String),
    Literal(Value),
    /// Parâmetro `$n` (1-based). Sem valor vinculado, a avaliação gera `42P02`.
    Param(usize),
    /// `DEFAULT` em `VALUES` de INSERT: usa o padrão da coluna. Em outro lugar gera `0A000`.
    Default,
    /// Função de sistema sem argumentos (ex.: `version()`). A sessão a resolve antes da execução.
    Function(String),
    Not(Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
    Compare {
        op: CmpOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    IsNull {
        expr: Box<Expr>,
        negated: bool,
    },
    /// `expr [NOT] LIKE pattern`, e `ILIKE` quando `insensitive`. `%` casa qualquer sequência,
    /// `_` um caractere, e `\` escapa o seguinte.
    Like {
        expr: Box<Expr>,
        pattern: Box<Expr>,
        negated: bool,
        insensitive: bool,
    },
    /// `coalesce(a, b, ...)`: o primeiro valor que não é NULL.
    Coalesce(Vec<Expr>),
    /// `CASE WHEN c THEN r ... ELSE d END`. A forma simples (`CASE x WHEN v`) chega como
    /// `x = v` em cada condição. Sem `ELSE`, o resultado é NULL.
    Case {
        whens: Vec<(Expr, Expr)>,
        default: Option<Box<Expr>>,
    },
    /// `left op right`, com a promoção de tipos do Postgres. `NULL` propaga.
    Arith {
        op: ArithOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    /// Agregação sem `GROUP BY`. `arg` é `None` em `count(*)`.
    Aggregate {
        func: AggFunc,
        arg: Option<Box<Expr>>,
    },
    /// Chamada de função escalar com argumentos (`date_part`, `date_trunc`). `name` é minúsculo.
    Call {
        name: Box<str>,
        args: Box<[Expr]>,
    },
    /// `expr [NOT] IN (SELECT ...)` com subconsulta não correlacionada. Antes de executar, o
    /// executor troca a subconsulta por `InList`, com os valores que ela devolve.
    InSubquery {
        expr: Box<Expr>,
        select: Box<Select>,
        negated: bool,
    },
    /// `expr [NOT] IN (a, b, ...)`. Avaliado em laço, sem árvore de `OR` (que estoura a pilha
    /// com listas de milhares de valores).
    InList {
        expr: Box<Expr>,
        list: Box<[Expr]>,
        negated: bool,
    },
    /// `expr::tipo` ou `CAST(expr AS tipo)`. Um parâmetro dentro dele ganha o tipo pedido.
    Cast {
        expr: Box<Expr>,
        ty: DataType,
    },
}

/// `ON CONFLICT` de um INSERT.
#[derive(Debug, Clone, PartialEq)]
pub struct OnConflict {
    /// Colunas do árbitro. `None` só vale com `DO NOTHING`: conflita com qualquer chave única.
    pub target: Option<Vec<String>>,
    pub action: ConflictAction,
}

/// O que fazer quando a linha proposta conflita com uma existente.
#[derive(Debug, Clone, PartialEq)]
pub enum ConflictAction {
    DoNothing,
    /// `DO UPDATE SET`. Em cada expressão, `excluded.c` é a coluna `"excluded.c"` (a linha
    /// proposta), e `c` é a coluna da linha existente.
    DoUpdate(Vec<(String, Expr)>),
}

/// Operadores aritméticos suportados: `+` e `-`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArithOp {
    Add,
    Sub,
}

/// Funções de agregação suportadas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AggFunc {
    Count,
    Max,
    Min,
    Sum,
}

impl AggFunc {
    /// Nome da função como aparece no SQL, que também é o nome padrão da coluna.
    pub fn name(self) -> &'static str {
        match self {
            AggFunc::Count => "count",
            AggFunc::Max => "max",
            AggFunc::Min => "min",
            AggFunc::Sum => "sum",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum SelectItem {
    Wildcard,
    /// `alias.*`: todas as colunas de uma fonte do FROM (ver `Select::joins`).
    QualifiedWildcard(String),
    Expr {
        expr: Expr,
        alias: Option<String>,
    },
}

/// `SELECT DISTINCT` (`All`) ou `DISTINCT ON (expr, ...)` (`DistinctOn`).
#[derive(Debug, Clone, PartialEq)]
pub enum Distinct {
    All,
    DistinctOn(Vec<Expr>),
}

/// Tipo de junção. `CROSS JOIN` é `Inner` sem `on`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinKind {
    Inner,
    Left,
}

/// Tabela juntada no FROM. `on: None` é `CROSS JOIN`.
#[derive(Debug, Clone, PartialEq)]
pub struct Join {
    pub kind: JoinKind,
    pub table: TableName,
    pub alias: Option<String>,
    pub on: Option<Expr>,
    /// Tabela derivada (`JOIN (SELECT ...) AS x`). Antes da execução, vira uma tabela registrada
    /// e `table` aponta para ela.
    pub sub: Option<Box<Query>>,
}

/// Consulta que alimenta uma tabela derivada: um SELECT, ou um `UNION ALL` de SELECTs.
#[derive(Debug, Clone, PartialEq)]
pub enum Query {
    Select(Box<Select>),
    UnionAll(Vec<Select>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct OrderBy {
    pub expr: Expr,
    pub desc: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Select {
    pub from: Option<TableName>,
    /// Alias da tabela do FROM. Sem JOIN, o alias some na tradução (`normalize_alias`).
    pub from_alias: Option<String>,
    /// `FROM (SELECT ...) AS x`. Com esta origem, `from` fica vazio até a materialização.
    pub from_sub: Option<Box<Query>>,
    /// Tabelas juntadas depois do FROM, em ordem. Vazio em consulta de tabela única.
    pub joins: Vec<Join>,
    /// Expressões do GROUP BY. Vazio quando não há agrupamento.
    pub group_by: Vec<Expr>,
    /// Condição do HAVING, avaliada por grupo.
    pub having: Option<Expr>,
    /// `DISTINCT` ou `DISTINCT ON (...)`.
    pub distinct: Option<Distinct>,
    pub projection: Vec<SelectItem>,
    pub filter: Option<Expr>,
    pub order_by: Vec<OrderBy>,
    /// Expressões constantes, avaliadas antes de ler as linhas.
    pub limit: Option<Expr>,
    pub offset: Option<Expr>,
}

/// Constraint `UNIQUE` pedida em `CREATE TABLE` ou `ALTER TABLE`. Sem nome, o nome é gerado.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UniqueSpec {
    pub name: Option<String>,
    pub columns: Vec<String>,
}

/// O que acontece com a linha filha quando a linha referenciada some.
/// `RESTRICT` e `NO ACTION` são o mesmo comportamento aqui: `NoAction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FkAction {
    NoAction,
    Cascade,
    SetNull,
}

/// `FOREIGN KEY (colunas) REFERENCES tabela (colunas)` pedida em `CREATE` ou `ALTER`.
/// Sem `ref_columns`, a referência é à chave primária da tabela referenciada.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForeignKeySpec {
    pub name: Option<String>,
    pub columns: Vec<String>,
    pub ref_table: TableName,
    pub ref_columns: Option<Vec<String>>,
    pub on_delete: FkAction,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Statement {
    CreateSchema {
        name: String,
        if_not_exists: bool,
    },
    DropSchema {
        name: String,
        if_exists: bool,
        cascade: bool,
    },
    /// `ALTER TABLE t op, op`: as operações valem juntas (tudo ou nada).
    AlterTable {
        table: TableName,
        ops: Vec<AlterOp>,
    },
    /// `DROP TABLE [IF EXISTS] a, b`. Nenhuma tabela sai se alguma não existir (sem IF EXISTS).
    DropTable {
        names: Vec<TableName>,
        if_exists: bool,
        /// `CASCADE`: as chaves estrangeiras de outras tabelas que apontam para estas são removidas.
        cascade: bool,
    },
    SetSearchPath(Vec<String>),
    /// `SET <guc> = <valor>`, para parâmetros de configuração que não são `search_path`.
    SetGuc {
        name: String,
        value: String,
    },
    /// `SELECT set_config(nome, valor, local)`. Os argumentos são expressões, para aceitar `$n`.
    /// `local` ainda não é desfeito no fim da transação.
    SetConfig {
        name: Expr,
        value: Expr,
        local: Expr,
    },
    /// `SHOW <guc>`: uma linha com o valor do parâmetro na sessão.
    Show(String),
    CreateTable {
        name: TableName,
        columns: Vec<Column>,
        uniques: Vec<UniqueSpec>,
        fks: Vec<ForeignKeySpec>,
        if_not_exists: bool,
    },
    /// `CREATE [UNIQUE] INDEX [IF NOT EXISTS] [nome] ON tabela (colunas)`.
    CreateIndex {
        name: Option<String>,
        table: TableName,
        columns: Vec<String>,
        unique: bool,
        if_not_exists: bool,
        /// `WHERE` do índice parcial: só as linhas que satisfazem entram no índice.
        predicate: Option<Box<Expr>>,
    },
    /// `DROP INDEX [IF EXISTS] a, b`.
    DropIndex {
        names: Vec<String>,
        if_exists: bool,
    },
    Insert {
        table: TableName,
        /// Lista de colunas explícita; `None` significa todas, na ordem da tabela.
        columns: Option<Vec<String>>,
        /// Expressões por linha; são avaliadas antes de qualquer escrita.
        rows: Vec<Vec<Expr>>,
        /// `ON CONFLICT`, se houver.
        on_conflict: Option<OnConflict>,
    },
    Select(Box<Select>),
    /// `UPDATE t SET c = expr [, ...] [WHERE ...]`. Os valores de SET são avaliados sobre a linha antiga.
    Update {
        table: TableName,
        /// Pares (coluna, valor), na ordem do SQL.
        assignments: Vec<(String, Expr)>,
        filter: Option<Expr>,
        /// `UPDATE ... FROM fonte`: a fonte, com o formato de um JOIN (sem `on`; a condição é
        /// `filter`). Antes da execução, uma fonte derivada vira uma tabela registrada.
        from: Option<Box<Join>>,
    },
    /// `DELETE FROM t [WHERE ...]`.
    Delete {
        table: TableName,
        filter: Option<Expr>,
    },
    /// `BEGIN` (ou `START TRANSACTION`): abre uma transação na sessão.
    Begin,
    /// `COMMIT` (ou `END`): confirma a transação da sessão.
    Commit,
    /// `ROLLBACK` (ou `ABORT`): desfaz a transação da sessão.
    Rollback,
    /// INSERT, UPDATE ou DELETE com `RETURNING`: a projeção vale para cada linha afetada
    /// (as novas, em INSERT e UPDATE; as apagadas, em DELETE).
    Returning {
        stmt: Box<Statement>,
        items: Vec<SelectItem>,
    },
}

impl Statement {
    /// Tabela que um comando de escrita altera, se ele for um.
    pub fn write_table(&self) -> Option<&TableName> {
        match self {
            Statement::Insert { table, .. }
            | Statement::Update { table, .. }
            | Statement::Delete { table, .. } => Some(table),
            Statement::Returning { stmt, .. } => stmt.write_table(),
            _ => None,
        }
    }
}

/// Uma operação de `ALTER TABLE`.
#[derive(Debug, Clone, PartialEq)]
pub enum AlterOp {
    AddColumn {
        column: Column,
        if_not_exists: bool,
    },
    /// `ADD CONSTRAINT [nome] UNIQUE (colunas)`.
    AddUnique(UniqueSpec),
    /// `ADD CONSTRAINT [nome] FOREIGN KEY (...) REFERENCES ...`.
    AddForeignKey(ForeignKeySpec),
    /// `DROP COLUMN [IF EXISTS] nome [CASCADE]`. Com `CASCADE`, as chaves estrangeiras de outras
    /// tabelas que apontam para a coluna também caem.
    DropColumn {
        name: String,
        if_exists: bool,
        cascade: bool,
    },
}

/// Metadado de uma coluna do resultado.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnMeta {
    pub name: String,
    pub ty: DataType,
}

/// Resultado de um comando. Comandos sem linhas devolvem `rows` vazio.
#[derive(Debug, Clone, PartialEq)]
pub struct QueryResult {
    pub columns: Vec<ColumnMeta>,
    pub rows: Vec<Vec<Value>>,
    /// Tag de comando no formato do Postgres, por exemplo `INSERT 0 2` ou `SELECT 1`.
    pub command_tag: String,
}

/// Aplica `f` a cada expressão de topo do comando (sem descer nas subexpressões).
/// Chama `f` em cada expressão de primeiro nível de uma consulta (filtro, junções, agrupamento,
/// HAVING, DISTINCT ON, ordenação, projeção, limite e deslocamento). Não desce para dentro das
/// expressões nem para subconsultas.
pub(crate) fn for_each_root_mut(s: &mut Select, f: &mut dyn FnMut(&mut Expr)) {
    if let Some(e) = &mut s.filter {
        f(e);
    }
    for join in &mut s.joins {
        if let Some(e) = &mut join.on {
            f(e);
        }
    }
    for g in &mut s.group_by {
        f(g);
    }
    if let Some(e) = &mut s.having {
        f(e);
    }
    if let Some(Distinct::DistinctOn(exprs)) = &mut s.distinct {
        for e in exprs {
            f(e);
        }
    }
    for o in &mut s.order_by {
        f(&mut o.expr);
    }
    for item in &mut s.projection {
        if let SelectItem::Expr { expr, .. } = item {
            f(expr);
        }
    }
    if let Some(e) = &mut s.limit {
        f(e);
    }
    if let Some(e) = &mut s.offset {
        f(e);
    }
}

pub(crate) fn for_each_expr_mut(stmt: &mut Statement, f: &mut dyn FnMut(&mut Expr)) {
    match stmt {
        Statement::Select(s) => for_each_root_mut(s, f),
        Statement::SetConfig { name, value, local } => {
            f(name);
            f(value);
            f(local);
        }
        Statement::Insert {
            rows, on_conflict, ..
        } => {
            for row in rows {
                for e in row {
                    f(e);
                }
            }
            if let Some(OnConflict {
                action: ConflictAction::DoUpdate(assignment_list),
                ..
            }) = on_conflict
            {
                for (_, e) in assignment_list {
                    f(e);
                }
            }
        }
        Statement::Update {
            assignments,
            filter,
            ..
        } => {
            for (_, e) in assignments {
                f(e);
            }
            if let Some(e) = filter {
                f(e);
            }
        }
        Statement::Delete {
            filter: Some(e), ..
        } => f(e),
        Statement::Returning { stmt, items } => {
            for_each_expr_mut(stmt, f);
            for item in items {
                if let SelectItem::Expr { expr, .. } = item {
                    f(expr);
                }
            }
        }
        _ => {}
    }
}

/// Aplica `f` a um nó e depois a todos os seus filhos, em profundidade.
pub(crate) fn visit_mut(e: &mut Expr, f: &mut dyn FnMut(&mut Expr)) {
    f(e);
    match e {
        Expr::Column(_) | Expr::Literal(_) | Expr::Param(_) | Expr::Function(_) | Expr::Default => {
        }
        Expr::Aggregate { arg, .. } => {
            if let Some(a) = arg {
                visit_mut(a, f);
            }
        }
        Expr::Like { expr, pattern, .. } => {
            visit_mut(expr, f);
            visit_mut(pattern, f);
        }
        Expr::Coalesce(args) => {
            for a in args {
                visit_mut(a, f);
            }
        }
        Expr::Case { whens, default } => {
            for (c, r) in whens.iter_mut() {
                visit_mut(c, f);
                visit_mut(r, f);
            }
            if let Some(d) = default {
                visit_mut(d, f);
            }
        }
        Expr::Call { args, .. } => {
            for a in args.iter_mut() {
                visit_mut(a, f);
            }
        }
        Expr::Not(x) | Expr::IsNull { expr: x, .. } => visit_mut(x, f),
        // Só a expressão à esquerda: a subconsulta tem escopo próprio (outras tabelas).
        Expr::InSubquery { expr, .. } => visit_mut(expr, f),
        Expr::InList { expr, list, .. } => {
            visit_mut(expr, f);
            for a in list.iter_mut() {
                visit_mut(a, f);
            }
        }
        Expr::Cast { expr, .. } => visit_mut(expr, f),
        Expr::And(a, b) | Expr::Or(a, b) => {
            visit_mut(a, f);
            visit_mut(b, f);
        }
        Expr::Compare { left, right, .. } | Expr::Arith { left, right, .. } => {
            visit_mut(left, f);
            visit_mut(right, f);
        }
    }
}
