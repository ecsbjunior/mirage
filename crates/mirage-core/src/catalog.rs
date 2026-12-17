use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};

use crate::error::{Error, Result, sqlstate};
use crate::index::{IndexKey, PkIndex};
use crate::plan::{AlterOp, Expr, FkAction, ForeignKeySpec, UniqueSpec};
use crate::types::{DataType, Value};

/// Nome de tabela, opcionalmente qualificado por schema. Já normalizado pelo chamador.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableName {
    pub schema: Option<String>,
    pub name: String,
}

impl TableName {
    pub fn unqualified(name: impl Into<String>) -> Self {
        Self {
            schema: None,
            name: name.into(),
        }
    }

    pub fn qualified(schema: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            schema: Some(schema.into()),
            name: name.into(),
        }
    }

    fn display(&self) -> String {
        match &self.schema {
            Some(s) => format!("{s}.{}", self.name),
            None => self.name.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Column {
    pub name: String,
    pub ty: DataType,
    pub not_null: bool,
    /// Limite de caracteres de `varchar(n)`. `None` quando não há limite.
    pub max_len: Option<usize>,
    /// Valor de `DEFAULT`: uma constante, ou o instante do comando (`now()`).
    pub default: Option<ColumnDefault>,
    /// Próximo valor de uma coluna `serial`. `None` nas demais colunas.
    pub serial_next: Option<i64>,
    /// Coluna de `PRIMARY KEY`. Implica `not_null` e valores únicos.
    pub primary_key: bool,
}

impl Column {
    /// Coluna simples, sem limite, padrão, serial nem chave.
    pub fn new(name: impl Into<String>, ty: DataType, not_null: bool) -> Self {
        Self {
            name: name.into(),
            ty,
            not_null,
            max_len: None,
            default: None,
            serial_next: None,
            primary_key: false,
        }
    }
}

/// `DEFAULT` de uma coluna.
#[derive(Debug, Clone, PartialEq)]
pub enum ColumnDefault {
    /// Constante, já convertida para o tipo da coluna.
    Literal(Value),
    /// `now()` ou `CURRENT_TIMESTAMP`: o instante do comando.
    Agora,
}

/// Valor de `DEFAULT now()` numa coluna do tipo `ty`. Só colunas de data aceitam.
pub(crate) fn now_for(ty: DataType, instant: i64) -> Result<Value> {
    match ty {
        DataType::Timestamp => Ok(Value::Timestamp(instant)),
        DataType::TimestampTz => Ok(Value::TimestampTz(instant)),
        other => Err(Error::new(
            sqlstate::DATATYPE_MISMATCH,
            format!(
                "column is of type {} but default expression is of type timestamp with time zone",
                other.name()
            ),
        )),
    }
}

/// Tabela com suas linhas. As linhas ficam na ordem de inserção.
#[derive(Debug, Clone)]
pub struct Table {
    pub name: String,
    pub columns: Vec<Column>,
    rows: Vec<Vec<Value>>,
    /// Índice da chave primária, quando a tabela tem uma. Aponta para posições em `rows`.
    pk: Option<PkIndex>,
    /// Índices secundários, incluindo os que impõem UNIQUE.
    indexes: Vec<Index>,
    /// Chaves estrangeiras desta tabela (ela é a filha).
    fks: Vec<ForeignKey>,
}

/// Depois de tirar a coluna `idx` da tabela pai, as posições da pai que vêm depois se deslocam.
fn remap_parent(fk: &mut ForeignKey, idx: usize) {
    for c in &mut fk.parent_columns {
        if *c > idx {
            *c -= 1;
        }
    }
}

/// Chave estrangeira guardada na tabela filha. As colunas são posições; a tabela pai é
/// guardada por nome, porque o catálogo não tem renomeação.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForeignKey {
    pub name: String,
    pub columns: Vec<usize>,
    pub parent_schema: String,
    pub parent_table: String,
    /// Colunas da tabela pai, na mesma ordem de `colunas`.
    pub parent_columns: Vec<usize>,
    pub on_delete: FkAction,
}

fn same_columns(a: &[usize], b: &[usize]) -> bool {
    a.len() == b.len() && a.iter().all(|x| b.contains(x))
}

/// Confere uma chave estrangeira pedida contra a tabela filha e a pai, e monta a chave.
fn validate_fk(
    child: &Table,
    spec: &ForeignKeySpec,
    parent: &Table,
    parent_schema: &str,
    parent_table: &str,
) -> Result<ForeignKey> {
    let name = spec
        .name
        .clone()
        .unwrap_or_else(|| format!("{}_{}_fkey", child.name, spec.columns.join("_")));
    let missing = |n: &str| {
        Error::new(
            sqlstate::UNDEFINED_COLUMN,
            format!(
                "column \"{n}\" referenced in foreign key constraint \"{name}\" does not exist"
            ),
        )
    };
    let columns = spec
        .columns
        .iter()
        .map(|n| child.column_index(n).ok_or_else(|| missing(n)))
        .collect::<Result<Vec<_>>>()?;
    let parent_names: Vec<String> = match &spec.ref_columns {
        Some(c) => c.clone(),
        None => match parent.pk_column() {
            Some(p) => vec![parent.columns[p].name.clone()],
            None => {
                return Err(Error::new(
                    sqlstate::INVALID_FOREIGN_KEY,
                    format!("there is no primary key for referenced table \"{parent_table}\""),
                ));
            }
        },
    };
    let parent_columns = parent_names
        .iter()
        .map(|n| parent.column_index(n).ok_or_else(|| missing(n)))
        .collect::<Result<Vec<_>>>()?;
    if columns.len() != parent_columns.len() {
        return Err(Error::new(
            sqlstate::INVALID_FOREIGN_KEY,
            "number of referencing and referenced columns for foreign key disagree",
        ));
    }
    for (c, p) in columns.iter().zip(&parent_columns) {
        if !crate::prepare::compatible(child.columns[*c].ty, parent.columns[*p].ty) {
            return Err(Error::new(
                sqlstate::DATATYPE_MISMATCH,
                format!("foreign key constraint \"{name}\" cannot be implemented"),
            ));
        }
    }
    if !parent.has_unique(&parent_columns) {
        return Err(Error::new(
            sqlstate::INVALID_FOREIGN_KEY,
            format!(
                "there is no unique constraint matching given keys for referenced table \"{parent_table}\""
            ),
        ));
    }
    Ok(ForeignKey {
        name,
        columns,
        parent_schema: parent_schema.to_owned(),
        parent_table: parent_table.to_owned(),
        parent_columns,
        on_delete: spec.on_delete,
    })
}

/// Cada linha da filha com valores não nulos na chave tem de achar a linha no pai.
fn check_rows(child: &Table, fk: &ForeignKey, parent: &Table) -> Result<()> {
    for row in child.rows() {
        let values: Vec<Value> = fk.columns.iter().map(|&c| row[c].clone()).collect();
        if values.iter().any(Value::is_null) {
            continue;
        }
        if !parent.has_value(&fk.parent_columns, &values) {
            return Err(violation_insert(&child.name, &fk.name));
        }
    }
    Ok(())
}

/// Igualdade de chave entre valores de tipos inteiros diferentes (int4 aponta para int8).
pub(crate) fn same_key(a: &Value, b: &Value) -> bool {
    match (IndexKey::stored(a), IndexKey::stored(b)) {
        (Some(x), Some(y)) => x == y,
        _ => false,
    }
}

/// Violação do lado do pai: DELETE ou UPDATE de chave que a filha ainda referencia.
pub(crate) fn constraint_violation(parent: &str, name: &str, child: &str) -> Error {
    Error::new(
        sqlstate::FOREIGN_KEY_VIOLATION,
        format!(
            "update or delete on table \"{parent}\" violates foreign key constraint \"{name}\" on table \"{child}\""
        ),
    )
}

/// Violação do lado da filha: INSERT ou UPDATE com valor que não existe no pai.
pub(crate) fn violation_insert(child: &str, name: &str) -> Error {
    Error::new(
        sqlstate::FOREIGN_KEY_VIOLATION,
        format!("insert or update on table \"{child}\" violates foreign key constraint \"{name}\""),
    )
}

/// Índice secundário. Só os únicos guardam chaves e impõem a unicidade; os demais são apenas
/// catalogados e ainda não aceleram consultas.
#[derive(Debug, Clone)]
pub struct Index {
    pub name: String,
    pub cols: Vec<usize>,
    pub unique: bool,
    /// Predicado do índice parcial e o snapshot das colunas da tabela, na ordem em que as linhas
    /// as guardam. Um DROP COLUMN refaz o snapshot, porque as posições mudam.
    pred: Option<(Expr, Vec<Column>)>,
    keys: HashMap<Vec<IndexKey>, usize>,
}

impl Index {
    /// O predicado parcial usa a coluna `nome`.
    fn mentions_column(&self, name: &str) -> bool {
        let Some((pred, _)) = &self.pred else {
            return false;
        };
        let mut copy = pred.clone();
        let mut found_any = false;
        crate::plan::visit_mut(&mut copy, &mut |e| {
            if let Expr::Column(c) = e
                && c == name
            {
                found_any = true;
            }
        });
        found_any
    }

    /// Chave da linha nestas colunas. `None` quando alguma coluna é NULL: NULL não repete.
    /// Também `None` quando a linha não satisfaz o predicado de um índice parcial.
    pub(crate) fn key_of(&self, row: &[Value]) -> Option<Vec<IndexKey>> {
        if let Some((pred, cols)) = &self.pred {
            // Predicado inválido não chega aqui: é checado no CREATE INDEX. NULL também fica fora.
            let v = crate::exec::eval(pred, row, cols).unwrap_or(Value::Null);
            if !crate::exec::passes(&v) {
                return None;
            }
        }
        self.cols
            .iter()
            .map(|&c| IndexKey::stored(&row[c]))
            .collect()
    }

    /// Posição da linha com esta chave, se existir.
    pub(crate) fn holds(&self, key: &[IndexKey]) -> Option<usize> {
        self.keys.get(key).copied()
    }
}

impl Table {
    fn new(name: String, columns: Vec<Column>) -> Self {
        let pk = columns.iter().position(|c| c.primary_key).map(PkIndex::new);
        Self {
            name,
            columns,
            rows: Vec::new(),
            pk,
            indexes: Vec::new(),
            fks: Vec::new(),
        }
    }

    /// Existe linha com estes valores nestas colunas. Usa a chave primária ou o índice único
    /// com as mesmas colunas, quando há; senão, varre as linhas.
    pub(crate) fn has_value(&self, cols: &[usize], values: &[Value]) -> bool {
        if let [c] = cols
            && self.pk_column() == Some(*c)
        {
            return IndexKey::stored(&values[0]).is_some_and(|k| self.pk_lookup(&k).is_some());
        }
        if let Some(idx) = self
            .indexes
            .iter()
            .find(|i| i.unique && i.pred.is_none() && same_columns(&i.cols, cols))
        {
            let key: Option<Vec<IndexKey>> = idx
                .cols
                .iter()
                .map(|c| {
                    let p = cols.iter().position(|x| x == c)?;
                    IndexKey::stored(&values[p])
                })
                .collect();
            return key.is_some_and(|k| idx.holds(&k).is_some());
        }
        self.rows
            .iter()
            .any(|r| cols.iter().zip(values).all(|(c, v)| same_key(&r[*c], v)))
    }

    /// Posição da linha com estes valores nas colunas `cols`, pela chave primária ou por um
    /// índice único com exatamente essas colunas. Valor nulo nunca casa.
    pub(crate) fn position_of(&self, cols: &[usize], values: &[Value]) -> Option<usize> {
        if let [c] = cols
            && self.pk_column() == Some(*c)
        {
            return IndexKey::stored(&values[0]).and_then(|k| self.pk_lookup(&k));
        }
        let idx = self
            .indexes
            .iter()
            .find(|i| i.unique && i.pred.is_none() && same_columns(&i.cols, cols))?;
        let key: Option<Vec<IndexKey>> = idx
            .cols
            .iter()
            .map(|c| {
                let p = cols.iter().position(|x| x == c)?;
                IndexKey::stored(&values[p])
            })
            .collect();
        idx.holds(&key?)
    }

    /// Posição da linha que conflita com `row` em alguma chave única (chave primária ou índice).
    pub(crate) fn any_position(&self, row: &[Value]) -> Option<usize> {
        if let Some(c) = self.pk_column()
            && let Some(k) = IndexKey::stored(&row[c])
            && let Some(p) = self.pk_lookup(&k)
        {
            return Some(p);
        }
        self.indexes
            .iter()
            .filter(|i| i.unique)
            .find_map(|i| i.key_of(row).and_then(|k| i.holds(&k)))
    }

    /// Estas colunas formam a chave primária ou um índice único (é o que a chave estrangeira pede).
    pub(crate) fn has_unique(&self, cols: &[usize]) -> bool {
        self.pk_column().is_some_and(|p| same_columns(&[p], cols))
            || self
                .indexes
                .iter()
                .any(|i| i.unique && i.pred.is_none() && same_columns(&i.cols, cols))
    }

    /// Chaves estrangeiras desta tabela (ela é a filha).
    pub fn fks(&self) -> &[ForeignKey] {
        &self.fks
    }

    /// Tabela só de leitura, montada na hora (as views de `information_schema`).
    fn with_rows(name: &str, columns: Vec<Column>, rows: Vec<Vec<Value>>) -> Table {
        let mut t = Table::new(name.to_owned(), columns);
        t.rows = rows;
        t
    }

    pub fn indexes(&self) -> &[Index] {
        &self.indexes
    }

    pub(crate) fn add_index(&mut self, idx: Index) {
        self.indexes.push(idx);
    }

    /// Tabela sem linhas e sem índices, só com colunas. Usada para resolver nomes num JOIN.
    pub(crate) fn vista(columns: Vec<Column>) -> Table {
        Table {
            name: String::new(),
            columns,
            rows: Vec::new(),
            pk: None,
            indexes: Vec::new(),
            fks: Vec::new(),
        }
    }

    /// Tabela derivada: colunas e linhas já calculadas, sem chave nem índice.
    pub(crate) fn derived(columns: Vec<Column>, rows: Vec<Vec<Value>>) -> Table {
        Table {
            name: String::new(),
            columns,
            rows,
            pk: None,
            indexes: Vec::new(),
            fks: Vec::new(),
        }
    }

    pub fn column_index(&self, name: &str) -> Option<usize> {
        self.columns.iter().position(|c| c.name == name)
    }

    /// Acrescenta uma coluna no fim. As linhas existentes recebem `padding`.
    /// Tira a coluna `idx`. Caem junto os índices (e o predicado parcial) que usam a coluna, a
    /// chave primária se ela for a chave, e as chaves estrangeiras da tabela que a usam. As
    /// posições que vêm depois são deslocadas. Como no PostgreSQL.
    pub(crate) fn drop_column(&mut self, idx: usize) {
        let name = self.columns[idx].name.clone();
        self.indexes
            .retain(|i| !i.cols.contains(&idx) && !i.mentions_column(&name));
        for i in &mut self.indexes {
            for c in &mut i.cols {
                if *c > idx {
                    *c -= 1;
                }
            }
        }
        if self.pk.as_ref().is_some_and(|pk| pk.col == idx) {
            self.pk = None;
        } else if let Some(pk) = &mut self.pk
            && pk.col > idx
        {
            pk.col -= 1;
        }
        self.fks.retain(|fk| !fk.columns.contains(&idx));
        for fk in &mut self.fks {
            for c in &mut fk.columns {
                if *c > idx {
                    *c -= 1;
                }
            }
        }
        self.columns.remove(idx);
        for row in &mut self.rows {
            row.remove(idx);
        }
        // O predicado não usa a coluna dropada (esses índices já caíram), mas lê as posições pelo
        // snapshot: refaz o snapshot com as colunas atuais.
        let columns = self.columns.clone();
        for i in &mut self.indexes {
            if let Some((_, cols)) = &mut i.pred {
                *cols = columns.clone();
            }
        }
    }

    pub(crate) fn add_column(&mut self, column: Column, padding: Value) {
        self.columns.push(column);
        for row in &mut self.rows {
            row.push(padding.clone());
        }
    }

    pub fn rows(&self) -> &[Vec<Value>] {
        &self.rows
    }

    /// Posição da linha com esta chave primária, se a tabela tem chave e ela existe.
    pub fn pk_lookup(&self, key: &IndexKey) -> Option<usize> {
        self.pk.as_ref()?.get(key)
    }

    /// Coluna da chave primária, se houver.
    pub fn pk_column(&self) -> Option<usize> {
        self.pk.as_ref().map(|pk| pk.col)
    }

    /// Acrescenta linhas já validadas, no fim da tabela, e as indexa.
    pub(crate) fn append(&mut self, rows: Vec<Vec<Value>>) {
        for row in rows {
            if let Some(pk) = &mut self.pk
                && let Some(key) = IndexKey::stored(&row[pk.col])
            {
                pk.insert(key, self.rows.len());
            }
            for idx in self.indexes.iter_mut().filter(|i| i.unique) {
                if let Some(key) = idx.key_of(&row) {
                    idx.keys.insert(key, self.rows.len());
                }
            }
            self.rows.push(row);
        }
    }

    /// Troca as linhas nas posições dadas. Só mexe no índice das chaves que mudaram: primeiro
    /// tira todas as antigas, depois põe as novas, para que uma troca de chaves não colida.
    pub(crate) fn replace(&mut self, new_rows: Vec<(usize, Vec<Value>)>) {
        for idx in self.indexes.iter_mut().filter(|i| i.unique) {
            let mut enter = Vec::new();
            for (p, row) in &new_rows {
                let old = idx.key_of(&self.rows[*p]);
                let new_item = idx.key_of(row);
                if old != new_item {
                    if let Some(key) = old {
                        idx.keys.remove(&key);
                    }
                    if let Some(key) = new_item {
                        enter.push((key, *p));
                    }
                }
            }
            for (key, p) in enter {
                idx.keys.insert(key, p);
            }
        }
        if let Some(pk) = &mut self.pk {
            let mut enter = Vec::new();
            for (p, row) in &new_rows {
                let old = IndexKey::stored(&self.rows[*p][pk.col]);
                let new_item = IndexKey::stored(&row[pk.col]);
                if old != new_item {
                    if let Some(key) = old {
                        pk.remove(&key);
                    }
                    if let Some(key) = new_item {
                        enter.push((key, *p));
                    }
                }
            }
            for (key, p) in enter {
                pk.insert(key, p);
            }
        }
        for (p, row) in new_rows {
            self.rows[p] = row;
        }
    }

    /// Remove as linhas nas posições dadas (em qualquer ordem, sem repetição) e mantém a ordem
    /// das demais. O índice perde as chaves removidas e as posições restantes são descontadas.
    pub(crate) fn delete(&mut self, positions: &[usize]) {
        let mut removed_rows = positions.to_vec();
        removed_rows.sort_unstable();
        removed_rows.dedup();
        for idx in self.indexes.iter_mut().filter(|i| i.unique) {
            for &p in &removed_rows {
                if let Some(key) = idx.key_of(&self.rows[p]) {
                    idx.keys.remove(&key);
                }
            }
            for pos in idx.keys.values_mut() {
                *pos -= removed_rows.partition_point(|&r| r < *pos);
            }
        }
        if let Some(pk) = &mut self.pk {
            for &p in &removed_rows {
                if let Some(key) = IndexKey::stored(&self.rows[p][pk.col]) {
                    pk.remove(&key);
                }
            }
            pk.shift_after_delete(&removed_rows);
        }
        let mut i = 0;
        self.rows.retain(|_| {
            let keep = removed_rows.binary_search(&i).is_err();
            i += 1;
            keep
        });
    }

    /// Chaves do índice, para testar que ele segue as linhas.
    #[cfg(test)]
    pub(crate) fn pk_entries(&self) -> std::collections::HashMap<IndexKey, usize> {
        self.pk.as_ref().map(PkIndex::entries).unwrap_or_default()
    }
}

#[derive(Debug, Clone, Default)]
pub struct Schema {
    tables: BTreeMap<String, Table>,
}

impl Schema {
    pub fn table(&self, name: &str) -> Option<&Table> {
        self.tables.get(name)
    }

    pub fn table_names(&self) -> impl Iterator<Item = &str> {
        self.tables.keys().map(String::as_str)
    }
}

/// Banco em memória: schemas e tabelas. O `search_path` fica na `Session`.
#[derive(Debug, Clone)]
pub struct Database {
    schemas: BTreeMap<String, Schema>,
    /// Incrementado a cada comando de escrita no banco compartilhado. `COMMIT` usa para
    /// detectar escrita concorrente.
    version: u64,
    /// Tabelas derivadas materializadas no comando em curso (schema `DERIVADA_SCHEMA`). Somem
    /// ao fim do comando; ver `derived.rs`.
    derived: BTreeMap<String, Table>,
}

/// Schema reservado das tabelas derivadas do comando em curso. Não aparece no catálogo.
pub(crate) const DERIVED_SCHEMA: &str = "$derivada";

impl Database {
    /// Cria um banco com o schema `public`.
    pub fn new() -> Self {
        let mut schemas = BTreeMap::new();
        schemas.insert("public".to_owned(), Schema::default());
        Self {
            schemas,
            version: 0,
            derived: BTreeMap::new(),
        }
    }

    /// Registra uma tabela derivada materializada e devolve o nome que a consulta deve usar.
    pub(crate) fn register_derived(&mut self, table: Table) -> TableName {
        let name = format!("d{}", self.derived.len() + 1);
        let mut table = table;
        table.name = name.clone();
        self.derived.insert(name.clone(), table);
        TableName {
            schema: Some(DERIVED_SCHEMA.to_owned()),
            name,
        }
    }

    /// Descarta as tabelas derivadas do comando.
    pub(crate) fn clear_derived(&mut self) {
        self.derived.clear();
    }

    pub fn version(&self) -> u64 {
        self.version
    }

    pub(crate) fn set_version(&mut self, version: u64) {
        self.version = version;
    }

    pub fn schema(&self, name: &str) -> Option<&Schema> {
        self.schemas.get(name)
    }

    pub fn schema_names(&self) -> impl Iterator<Item = &str> {
        self.schemas.keys().map(String::as_str)
    }

    /// Cria um schema. Retorna `false` se ele já existia e `if_not_exists` foi pedido.
    pub fn create_schema(&mut self, name: &str, if_not_exists: bool) -> Result<bool> {
        if self.schemas.contains_key(name) {
            return if if_not_exists {
                Ok(false)
            } else {
                Err(Error::new(
                    sqlstate::DUPLICATE_SCHEMA,
                    format!("schema \"{name}\" already exists"),
                ))
            };
        }
        self.schemas.insert(name.to_owned(), Schema::default());
        Ok(true)
    }

    /// Remove tabelas. Todas são localizadas antes de qualquer remoção, então um nome
    /// inexistente (sem `if_exists`) não remove nada.
    /// Tabela de um schema e nome, se existir.
    pub(crate) fn table_in(&self, schema: &str, table: &str) -> Option<&Table> {
        self.schemas.get(schema)?.tables.get(table)
    }

    pub(crate) fn table_in_mut(&mut self, schema: &str, table: &str) -> Option<&mut Table> {
        self.schemas.get_mut(schema)?.tables.get_mut(table)
    }

    /// Chaves estrangeiras de outras tabelas que apontam para esta: (schema da filha, tabela
    /// da filha, chave).
    pub(crate) fn foreign_keys_to(
        &self,
        schema: &str,
        table: &str,
    ) -> Vec<(String, String, ForeignKey)> {
        let mut out = Vec::new();
        for (s, sc) in &self.schemas {
            for (t, tb) in &sc.tables {
                for fk in &tb.fks {
                    if fk.parent_schema == schema && fk.parent_table == table {
                        out.push((s.clone(), t.clone(), fk.clone()));
                    }
                }
            }
        }
        out
    }

    pub fn drop_tables(
        &mut self,
        names: &[TableName],
        search_path: &[String],
        if_exists: bool,
        cascade: bool,
    ) -> Result<()> {
        let mut targets = Vec::with_capacity(names.len());
        for name in names {
            match self.locate(name, search_path) {
                Ok(place) => targets.push(place),
                Err(e) if if_exists && e.code() == sqlstate::UNDEFINED_TABLE => {}
                Err(e) => return Err(e),
            }
        }
        // Tabelas de fora do conjunto que apontam para as que saem: erro, ou (CASCADE) a chave
        // delas some junto. Tudo é conferido antes de mexer em qualquer tabela.
        let mut out_key: Vec<(String, String, String, String, String)> = Vec::new();
        for (schema, table) in &targets {
            for (cs, ct, fk) in self.foreign_keys_to(schema, table) {
                if targets.contains(&(cs.clone(), ct.clone())) {
                    continue;
                }
                if !cascade {
                    return Err(Error::new(
                        sqlstate::DEPENDENT_OBJECTS_STILL_EXIST,
                        format!(
                            "cannot drop table {table} because other objects depend on it: constraint \"{}\" on table \"{ct}\"",
                            fk.name
                        ),
                    ));
                }
                out_key.push((cs, ct, fk.name, schema.clone(), table.clone()));
            }
        }
        for (cs, ct, name, ps, pt) in out_key {
            if let Some(t) = self
                .schemas
                .get_mut(&cs)
                .and_then(|s| s.tables.get_mut(&ct))
            {
                t.fks
                    .retain(|f| !(f.name == name && f.parent_schema == ps && f.parent_table == pt));
            }
        }
        for (schema, table) in targets {
            if let Some(sc) = self.schemas.get_mut(&schema) {
                sc.tables.remove(&table);
            }
        }
        Ok(())
    }

    /// Aplica as operações de `ALTER TABLE` numa cópia da tabela. Se alguma falhar, nada muda.
    pub fn alter_table(
        &mut self,
        name: &TableName,
        search_path: &[String],
        ops: Vec<AlterOp>,
        instant: i64,
    ) -> Result<()> {
        let (schema, table) = self.locate(name, search_path)?;
        let mut occupied = schema_names(&self.schemas[&schema]);
        let mut table_def = self.schemas[&schema].tables[&table].clone();
        let mut pending: BTreeMap<(String, String), Vec<ForeignKey>> = BTreeMap::new();
        for op in ops {
            match op {
                AlterOp::AddUnique(spec) => {
                    add_uniques(&mut table_def, &mut occupied, std::slice::from_ref(&spec))?;
                }
                AlterOp::AddForeignKey(spec) => {
                    let own = spec.ref_table.name == table
                        && spec.ref_table.schema.as_deref().is_none_or(|s| s == schema);
                    let (ps, pt) = if own {
                        (schema.clone(), table.clone())
                    } else {
                        self.locate(&spec.ref_table, search_path)?
                    };
                    let copy;
                    let parent: &Table = if own {
                        copy = table_def.clone();
                        &copy
                    } else {
                        &self.schemas[&ps].tables[&pt]
                    };
                    let key = validate_fk(&table_def, &spec, parent, &ps, &pt)?;
                    check_rows(&table_def, &key, parent)?;
                    table_def.fks.push(key);
                }
                AlterOp::DropColumn {
                    name: column_name,
                    if_exists,
                    cascade,
                } => {
                    let Some(idx) = table_def.column_index(&column_name) else {
                        if if_exists {
                            continue;
                        }
                        return Err(Error::new(
                            sqlstate::UNDEFINED_COLUMN,
                            format!(
                                "column \"{column_name}\" of relation \"{}\" does not exist",
                                name.display()
                            ),
                        ));
                    };
                    // Chave que aponta para a coluna: a que usa a coluna como pai.
                    let points_to = |fk: &ForeignKey| {
                        fk.parent_schema == schema
                            && fk.parent_table == table
                            && fk.parent_columns.contains(&idx)
                    };
                    // Tabelas de fora que têm chave para esta. A lista de chaves delas é copiada em
                    // `pending` e só volta ao catálogo no fim, então um erro no meio não deixa nada
                    // alterado (inclusive numa ALTER com várias operações).
                    let mut dependents: Vec<(String, String)> = Vec::new();
                    let mut blocks = false;
                    for (s, sc) in &self.schemas {
                        for (t, tb) in &sc.tables {
                            if s == &schema && t == &table {
                                continue;
                            }
                            let fks = pending.get(&(s.clone(), t.clone())).unwrap_or(&tb.fks);
                            if fks
                                .iter()
                                .any(|fk| fk.parent_schema == schema && fk.parent_table == table)
                            {
                                dependents.push((s.clone(), t.clone()));
                                blocks |= fks.iter().any(&points_to);
                            }
                        }
                    }
                    let own_blocks = table_def
                        .fks
                        .iter()
                        .any(|fk| points_to(fk) && !fk.columns.contains(&idx));
                    if (blocks || own_blocks) && !cascade {
                        return Err(Error::new(
                            sqlstate::DEPENDENT_OBJECTS_STILL_EXIST,
                            format!(
                                "cannot drop column {column_name} of table {} because other objects depend on it",
                                name.display()
                            ),
                        ));
                    }
                    for key in dependents {
                        let fks = pending
                            .entry(key.clone())
                            .or_insert_with(|| self.schemas[&key.0].tables[&key.1].fks.clone());
                        fks.retain(|fk| !points_to(fk));
                        for fk in fks.iter_mut() {
                            if fk.parent_schema == schema && fk.parent_table == table {
                                remap_parent(fk, idx);
                            }
                        }
                    }
                    // Auto-referência: a própria tabela também é pai.
                    table_def.fks.retain(|fk| !points_to(fk));
                    for fk in table_def.fks.iter_mut() {
                        if fk.parent_schema == schema && fk.parent_table == table {
                            remap_parent(fk, idx);
                        }
                    }
                    table_def.drop_column(idx);
                }
                AlterOp::AddColumn {
                    mut column,
                    if_not_exists,
                } => {
                    if let Some(ColumnDefault::Literal(v)) = column.default.take() {
                        column.default = Some(ColumnDefault::Literal(v.coerce_to(column.ty)?));
                    }
                    if table_def.column_index(&column.name).is_some() {
                        if if_not_exists {
                            continue;
                        }
                        return Err(Error::new(
                            sqlstate::DUPLICATE_COLUMN,
                            format!(
                                "column \"{}\" of relation \"{}\" already exists",
                                column.name,
                                name.display()
                            ),
                        ));
                    }
                    if column.primary_key {
                        return Err(if table_def.pk_column().is_some() {
                            Error::new(
                                sqlstate::INVALID_TABLE_DEFINITION,
                                format!(
                                    "multiple primary keys for table \"{}\" are not allowed",
                                    name.display()
                                ),
                            )
                        } else {
                            Error::new(
                                sqlstate::FEATURE_NOT_SUPPORTED,
                                "ADD COLUMN com PRIMARY KEY ainda não é suportado",
                            )
                        });
                    }
                    let padding = match &column.default {
                        None => Value::Null,
                        Some(ColumnDefault::Literal(v)) => v.clone(),
                        Some(ColumnDefault::Agora) => now_for(column.ty, instant)?,
                    };
                    if column.not_null && padding.is_null() && !table_def.rows().is_empty() {
                        return Err(Error::new(
                            sqlstate::NOT_NULL_VIOLATION,
                            format!(
                                "column \"{}\" of relation \"{}\" contains null values",
                                column.name,
                                name.display()
                            ),
                        ));
                    }
                    table_def.add_column(column, padding);
                }
            }
        }
        for ((s, t), fks) in pending {
            if let Some(tb) = self
                .schemas
                .get_mut(&s)
                .and_then(|sc| sc.tables.get_mut(&t))
            {
                tb.fks = fks;
            }
        }
        self.schemas
            .get_mut(&schema)
            .expect("schema localizado")
            .tables
            .insert(table, table_def);
        Ok(())
    }

    pub fn drop_schema(&mut self, name: &str, if_exists: bool, cascade: bool) -> Result<()> {
        let Some(schema) = self.schemas.get(name) else {
            return if if_exists {
                Ok(())
            } else {
                Err(schema_missing(name))
            };
        };
        if !cascade && !schema.tables.is_empty() {
            return Err(Error::new(
                sqlstate::DEPENDENT_OBJECTS_STILL_EXIST,
                format!("cannot drop schema {name} because other objects depend on it"),
            ));
        }
        self.schemas.remove(name);
        // CASCADE: chaves de outros schemas que apontavam para o schema removido somem junto.
        for sc in self.schemas.values_mut() {
            for tb in sc.tables.values_mut() {
                tb.fks.retain(|f| f.parent_schema != name);
            }
        }
        Ok(())
    }

    /// Cria uma tabela. Sem schema explícito, usa o primeiro schema existente de `search_path`.
    pub fn create_table(
        &mut self,
        name: &TableName,
        columns: Vec<Column>,
        uniques: &[UniqueSpec],
        fks: &[ForeignKeySpec],
        if_not_exists: bool,
        search_path: &[String],
    ) -> Result<()> {
        let mut columns = columns;
        for col in &mut columns {
            if let Some(default) = col.default.take() {
                col.default = Some(match default {
                    ColumnDefault::Literal(v) => ColumnDefault::Literal(v.coerce_to(col.ty)?),
                    ColumnDefault::Agora => {
                        now_for(col.ty, 0)?;
                        ColumnDefault::Agora
                    }
                });
            }
        }
        let schema_name = match &name.schema {
            Some(s) => {
                if !self.schemas.contains_key(s) {
                    return Err(schema_missing(s));
                }
                s.clone()
            }
            None => search_path
                .iter()
                .find(|s| self.schemas.contains_key(*s))
                .cloned()
                .ok_or_else(|| {
                    Error::new(
                        sqlstate::INVALID_SCHEMA_NAME,
                        "no schema has been selected to create in",
                    )
                })?,
        };

        let schema = self
            .schemas
            .get_mut(&schema_name)
            .expect("schema verificado acima");
        if schema.tables.contains_key(&name.name) {
            return if if_not_exists {
                Ok(())
            } else {
                Err(Error::new(
                    sqlstate::DUPLICATE_TABLE,
                    format!("relation \"{}\" already exists", name.display()),
                ))
            };
        }
        if schema_names(schema).contains(&name.name) {
            return Err(relation_exists(&name.name));
        }
        let mut table = Table::new(name.name.clone(), columns);
        let mut occupied = schema_names(schema);
        occupied.insert(name.name.clone());
        add_uniques(&mut table, &mut occupied, uniques)?;
        // Chaves estrangeiras: a tabela pode apontar para si mesma (o pai é a própria tabela nova).
        for spec in fks {
            let own = spec.ref_table.name == name.name
                && spec
                    .ref_table
                    .schema
                    .as_deref()
                    .is_none_or(|s| s == schema_name);
            let key = if own {
                validate_fk(&table, spec, &table, &schema_name, &name.name)?
            } else {
                let (s, t) = self.locate(&spec.ref_table, search_path)?;
                let parent = &self.schemas[&s].tables[&t];
                validate_fk(&table, spec, parent, &s, &t)?
            };
            table.fks.push(key);
        }
        self.schemas
            .get_mut(&schema_name)
            .expect("schema verificado acima")
            .tables
            .insert(name.name.clone(), table);
        Ok(())
    }

    /// `CREATE [UNIQUE] INDEX`. Sem nome, o nome vem do padrão do Postgres (`tabela_colunas_idx`).
    #[allow(clippy::too_many_arguments)]
    pub fn create_index(
        &mut self,
        table: &TableName,
        search_path: &[String],
        name: Option<String>,
        columns: &[String],
        unique: bool,
        if_not_exists: bool,
        predicate: Option<Expr>,
    ) -> Result<()> {
        let (schema, tname) = self.locate(table, search_path)?;
        let sc = &self.schemas[&schema];
        let table_def = &sc.tables[&tname];
        let cols = columns_of_index(table_def, columns)?;
        let occupied = schema_names(sc);
        let name = match name {
            Some(n) if occupied.contains(&n) => {
                return if if_not_exists {
                    Ok(())
                } else {
                    Err(relation_exists(&n))
                };
            }
            Some(n) => n,
            None => name_free(&format!("{tname}_{}_idx", columns.join("_")), &occupied),
        };
        let idx = build_index(table_def, name, cols, unique, predicate)?;
        self.schemas
            .get_mut(&schema)
            .and_then(|sc| sc.tables.get_mut(&tname))
            .expect("tabela localizada")
            .add_index(idx);
        Ok(())
    }

    /// `DROP INDEX [IF EXISTS]`: procura pelo nome nos schemas do `search_path`. Confere tudo
    /// antes de remover, como `drop_tables`.
    pub fn drop_indexes(
        &mut self,
        names: &[String],
        search_path: &[String],
        if_exists: bool,
    ) -> Result<()> {
        let mut targets = Vec::new();
        for name in names {
            let found_row = search_path
                .iter()
                .filter_map(|s| self.schemas.get(s).map(|sc| (s, sc)))
                .find_map(|(s, sc)| {
                    sc.tables
                        .iter()
                        .find(|(_, t)| t.indexes.iter().any(|i| &i.name == name))
                        .map(|(tn, _)| (s.clone(), tn.clone()))
                });
            match found_row {
                Some((s, t)) => targets.push((s, t, name.clone())),
                None if if_exists => {}
                None => {
                    return Err(Error::new(
                        sqlstate::UNDEFINED_OBJECT,
                        format!("index \"{name}\" does not exist"),
                    ));
                }
            }
        }
        for (s, t, name) in targets {
            if let Some(table) = self
                .schemas
                .get_mut(&s)
                .and_then(|sc| sc.tables.get_mut(&t))
            {
                table.indexes.retain(|i| i.name != name);
            }
        }
        Ok(())
    }

    /// Localiza uma tabela e devolve o schema real em que ela está.
    pub fn locate(&self, name: &TableName, search_path: &[String]) -> Result<(String, String)> {
        let not_found = || {
            Error::new(
                sqlstate::UNDEFINED_TABLE,
                format!("relation \"{}\" does not exist", name.display()),
            )
        };
        match &name.schema {
            Some(s) => {
                let schema = self.schemas.get(s).ok_or_else(not_found)?;
                if schema.tables.contains_key(&name.name) {
                    Ok((s.clone(), name.name.clone()))
                } else {
                    Err(not_found())
                }
            }
            None => search_path
                .iter()
                .find(|s| {
                    self.schemas
                        .get(*s)
                        .is_some_and(|sc| sc.tables.contains_key(&name.name))
                })
                .map(|s| (s.clone(), name.name.clone()))
                .ok_or_else(not_found),
        }
    }

    pub fn table(&self, name: &TableName, search_path: &[String]) -> Result<&Table> {
        let (schema, table) = self.locate(name, search_path)?;
        Ok(&self.schemas[&schema].tables[&table])
    }

    /// Tabela para ler numa consulta. `information_schema.tables` e `information_schema.columns`
    /// são montadas na hora a partir do catálogo, com o nome do banco da sessão em
    /// `table_catalog`. As demais tabelas são as do banco, sem cópia.
    pub fn table_to_read<'a>(
        &'a self,
        name: &TableName,
        search_path: &[String],
        database: &str,
    ) -> Result<Cow<'a, Table>> {
        if name.schema.as_deref() == Some(DERIVED_SCHEMA) {
            return self
                .derived
                .get(&name.name)
                .map(Cow::Borrowed)
                .ok_or_else(|| Error::new(sqlstate::UNDEFINED_TABLE, "tabela derivada sumiu"));
        }
        if name.schema.as_deref() == Some("information_schema") {
            match name.name.as_str() {
                "tables" => return Ok(Cow::Owned(self.info_tables(database))),
                "columns" => return Ok(Cow::Owned(self.info_columns(database))),
                _ => {}
            }
        }
        Ok(Cow::Borrowed(self.table(name, search_path)?))
    }

    fn info_tables(&self, database: &str) -> Table {
        let columns = vec![
            Column::new("table_catalog", DataType::Text, false),
            Column::new("table_schema", DataType::Text, false),
            Column::new("table_name", DataType::Text, false),
            Column::new("table_type", DataType::Text, false),
        ];
        let rows = self
            .schemas
            .iter()
            .flat_map(|(s, sc)| {
                sc.tables.keys().map(move |t| {
                    vec![
                        Value::Text(database.to_owned()),
                        Value::Text(s.clone()),
                        Value::Text(t.clone()),
                        Value::Text("BASE TABLE".to_owned()),
                    ]
                })
            })
            .collect();
        Table::with_rows("tables", columns, rows)
    }

    fn info_columns(&self, database: &str) -> Table {
        let columns = vec![
            Column::new("table_catalog", DataType::Text, false),
            Column::new("table_schema", DataType::Text, false),
            Column::new("table_name", DataType::Text, false),
            Column::new("column_name", DataType::Text, false),
            Column::new("ordinal_position", DataType::Int4, false),
            Column::new("is_nullable", DataType::Text, false),
            Column::new("data_type", DataType::Text, false),
        ];
        let mut rows = Vec::new();
        for (s, sc) in &self.schemas {
            for (t, table) in &sc.tables {
                for (i, c) in table.columns.iter().enumerate() {
                    rows.push(vec![
                        Value::Text(database.to_owned()),
                        Value::Text(s.clone()),
                        Value::Text(t.clone()),
                        Value::Text(c.name.clone()),
                        Value::Int4(i as i32 + 1),
                        Value::Text(if c.not_null { "NO" } else { "YES" }.to_owned()),
                        Value::Text(c.ty.name().to_owned()),
                    ]);
                }
            }
        }
        Table::with_rows("columns", columns, rows)
    }

    pub(crate) fn table_mut(
        &mut self,
        name: &TableName,
        search_path: &[String],
    ) -> Result<&mut Table> {
        let (schema, table) = self.locate(name, search_path)?;
        Ok(self
            .schemas
            .get_mut(&schema)
            .and_then(|s| s.tables.get_mut(&table))
            .expect("tabela localizada acima"))
    }
}

impl Default for Database {
    fn default() -> Self {
        Self::new()
    }
}

fn relation_exists(name: &str) -> Error {
    Error::new(
        sqlstate::DUPLICATE_TABLE,
        format!("relation \"{name}\" already exists"),
    )
}

/// Nomes de tabelas e de índices do schema: eles dividem o mesmo espaço de nomes.
fn schema_names(schema: &Schema) -> HashSet<String> {
    let mut names = HashSet::new();
    for (name, table) in &schema.tables {
        names.insert(name.clone());
        names.extend(table.indexes.iter().map(|i| i.name.clone()));
    }
    names
}

/// `base`, ou `base1`, `base2`... quando `base` já está ocupado.
fn name_free(base: &str, occupied: &HashSet<String>) -> String {
    if !occupied.contains(base) {
        return base.to_owned();
    }
    (1..)
        .map(|n| format!("{base}{n}"))
        .find(|c| !occupied.contains(c))
        .expect("sempre há um nome livre")
}

fn columns_of_index(table: &Table, names: &[String]) -> Result<Vec<usize>> {
    names
        .iter()
        .map(|n| {
            table.column_index(n).ok_or_else(|| {
                Error::new(
                    sqlstate::UNDEFINED_COLUMN,
                    format!("column \"{n}\" does not exist"),
                )
            })
        })
        .collect()
}

/// Constrói um índice sobre uma tabela já existente. Com `unique`, confere as linhas atuais.
fn build_index(
    table: &Table,
    name: String,
    cols: Vec<usize>,
    unique: bool,
    predicate: Option<Expr>,
) -> Result<Index> {
    let mut idx = Index {
        name,
        cols,
        unique,
        pred: predicate.map(|e| (e, table.columns.clone())),
        keys: HashMap::new(),
    };
    if unique {
        for (p, row) in table.rows.iter().enumerate() {
            if let Some(key) = idx.key_of(row) {
                if idx.keys.contains_key(&key) {
                    return Err(Error::new(
                        sqlstate::UNIQUE_VIOLATION,
                        format!("could not create unique index \"{}\"", idx.name),
                    ));
                }
                idx.keys.insert(key, p);
            }
        }
    }
    Ok(idx)
}

/// Constraints UNIQUE de uma tabela. Sem nome, o nome é `tabela_colunas_key`, como no Postgres.
fn add_uniques(
    table: &mut Table,
    occupied: &mut HashSet<String>,
    specs: &[UniqueSpec],
) -> Result<()> {
    for spec in specs {
        let cols = columns_of_index(table, &spec.columns)?;
        let name = match &spec.name {
            Some(n) if occupied.contains(n) => return Err(relation_exists(n)),
            Some(n) => n.clone(),
            None => name_free(
                &format!("{}_{}_key", table.name, spec.columns.join("_")),
                occupied,
            ),
        };
        let idx = build_index(table, name.clone(), cols, true, None)?;
        table.add_index(idx);
        occupied.insert(name);
    }
    Ok(())
}

fn schema_missing(name: &str) -> Error {
    Error::new(
        sqlstate::INVALID_SCHEMA_NAME,
        format!("schema \"{name}\" does not exist"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// Índice esperado, refeito a partir das linhas (o que `rebuild` faria).
    fn expected_value(table: &Table) -> HashMap<IndexKey, usize> {
        let col = table.pk_column().expect("tabela com chave");
        table
            .rows()
            .iter()
            .enumerate()
            .filter_map(|(pos, row)| IndexKey::stored(&row[col]).map(|k| (k, pos)))
            .collect()
    }

    #[test]
    fn delete_in_middle_keeps_order_and_index() {
        let mut db = Database::new();
        let mut pk = Column::new("id", DataType::Int4, true);
        pk.primary_key = true;
        let cols = vec![pk, Column::new("n", DataType::Text, false)];
        db.create_table(
            &TableName::unqualified("t"),
            cols,
            &[],
            &[],
            false,
            &["public".into()],
        )
        .unwrap();
        let t = db
            .table_mut(&TableName::unqualified("t"), &["public".into()])
            .unwrap();
        t.append((1..=6).map(|i| vec![Value::Int4(i), Value::Null]).collect());

        t.delete(&[4, 1]);
        let ids: Vec<Value> = t.rows().iter().map(|r| r[0].clone()).collect();
        assert_eq!(
            ids,
            vec![
                Value::Int4(1),
                Value::Int4(3),
                Value::Int4(4),
                Value::Int4(6)
            ]
        );
        assert_eq!(t.pk_entries(), expected_value(t));
        assert_eq!(t.pk_lookup(&IndexKey::Int(2)), None);
        assert_eq!(t.pk_lookup(&IndexKey::Int(6)), Some(3));

        t.delete(&[]);
        assert_eq!(t.rows().len(), 4);
    }

    #[test]
    fn replace_swaps_keys_without_collision_and_keeps_index() {
        let mut db = Database::new();
        let mut pk = Column::new("id", DataType::Int4, true);
        pk.primary_key = true;
        let cols = vec![pk, Column::new("n", DataType::Text, false)];
        db.create_table(
            &TableName::unqualified("t"),
            cols,
            &[],
            &[],
            false,
            &["public".into()],
        )
        .unwrap();
        let t = db
            .table_mut(&TableName::unqualified("t"), &["public".into()])
            .unwrap();
        t.append(vec![
            vec![Value::Int4(1), Value::Null],
            vec![Value::Int4(2), Value::Null],
        ]);

        // Troca as chaves entre as duas linhas.
        t.replace(vec![
            (0, vec![Value::Int4(2), Value::Null]),
            (1, vec![Value::Int4(1), Value::Null]),
        ]);
        assert_eq!(t.pk_entries(), expected_value(t));
        assert_eq!(t.pk_lookup(&IndexKey::Int(1)), Some(1));
        assert_eq!(t.pk_lookup(&IndexKey::Int(2)), Some(0));
    }

    #[test]
    fn key_index_follows_each_append() {
        let mut db = Database::new();
        let mut pk = Column::new("id", DataType::Int4, true);
        pk.primary_key = true;
        let cols = vec![pk, Column::new("n", DataType::Text, false)];
        db.create_table(
            &TableName::unqualified("t"),
            cols,
            &[],
            &[],
            false,
            &["public".into()],
        )
        .unwrap();
        let t = db
            .table_mut(&TableName::unqualified("t"), &["public".into()])
            .unwrap();

        t.append(vec![
            vec![Value::Int4(10), Value::Null],
            vec![Value::Int4(20), Value::Null],
        ]);
        assert_eq!(t.pk_entries(), expected_value(t));
        t.append(vec![vec![Value::Int4(30), Value::Null]]);
        assert_eq!(t.pk_entries(), expected_value(t));
        assert_eq!(t.pk_lookup(&IndexKey::Int(20)), Some(1));
        assert_eq!(t.pk_lookup(&IndexKey::Int(99)), None);
    }
}
