use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};

use crate::error::{Error, Result, sqlstate};
use crate::index::{IndexKey, PkIndex};
use crate::plan::{AlterOp, UniqueSpec};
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
    Valor(Value),
    /// `now()` ou `CURRENT_TIMESTAMP`: o instante do comando.
    Agora,
}

/// Valor de `DEFAULT now()` numa coluna do tipo `ty`. Só colunas de data aceitam.
pub(crate) fn agora_para(ty: DataType, instante: i64) -> Result<Value> {
    match ty {
        DataType::Timestamp => Ok(Value::Timestamp(instante)),
        DataType::TimestampTz => Ok(Value::TimestampTz(instante)),
        outro => Err(Error::new(
            sqlstate::DATATYPE_MISMATCH,
            format!(
                "column is of type {} but default expression is of type timestamp with time zone",
                outro.name()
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
}

/// Índice secundário. Só os únicos guardam chaves e impõem a unicidade; os demais são apenas
/// catalogados e ainda não aceleram consultas.
#[derive(Debug, Clone)]
pub struct Index {
    pub name: String,
    pub cols: Vec<usize>,
    pub unique: bool,
    keys: HashMap<Vec<IndexKey>, usize>,
}

impl Index {
    /// Chave da linha nestas colunas. `None` quando alguma coluna é NULL: NULL não repete.
    pub(crate) fn key_of(&self, row: &[Value]) -> Option<Vec<IndexKey>> {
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
        }
    }

    /// Tabela só de leitura, montada na hora (as views de `information_schema`).
    fn com_linhas(name: &str, columns: Vec<Column>, rows: Vec<Vec<Value>>) -> Table {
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

    pub fn column_index(&self, name: &str) -> Option<usize> {
        self.columns.iter().position(|c| c.name == name)
    }

    /// Acrescenta uma coluna no fim. As linhas existentes recebem `preenchimento`.
    pub(crate) fn add_column(&mut self, column: Column, preenchimento: Value) {
        self.columns.push(column);
        for row in &mut self.rows {
            row.push(preenchimento.clone());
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
    pub(crate) fn replace(&mut self, novas: Vec<(usize, Vec<Value>)>) {
        for idx in self.indexes.iter_mut().filter(|i| i.unique) {
            let mut entrar = Vec::new();
            for (p, row) in &novas {
                let antiga = idx.key_of(&self.rows[*p]);
                let nova = idx.key_of(row);
                if antiga != nova {
                    if let Some(key) = antiga {
                        idx.keys.remove(&key);
                    }
                    if let Some(key) = nova {
                        entrar.push((key, *p));
                    }
                }
            }
            for (key, p) in entrar {
                idx.keys.insert(key, p);
            }
        }
        if let Some(pk) = &mut self.pk {
            let mut entrar = Vec::new();
            for (p, row) in &novas {
                let antiga = IndexKey::stored(&self.rows[*p][pk.col]);
                let nova = IndexKey::stored(&row[pk.col]);
                if antiga != nova {
                    if let Some(key) = antiga {
                        pk.remove(&key);
                    }
                    if let Some(key) = nova {
                        entrar.push((key, *p));
                    }
                }
            }
            for (key, p) in entrar {
                pk.insert(key, p);
            }
        }
        for (p, row) in novas {
            self.rows[p] = row;
        }
    }

    /// Remove as linhas nas posições dadas (em qualquer ordem, sem repetição) e mantém a ordem
    /// das demais. O índice perde as chaves removidas e as posições restantes são descontadas.
    pub(crate) fn delete(&mut self, posicoes: &[usize]) {
        let mut removidas = posicoes.to_vec();
        removidas.sort_unstable();
        removidas.dedup();
        for idx in self.indexes.iter_mut().filter(|i| i.unique) {
            for &p in &removidas {
                if let Some(key) = idx.key_of(&self.rows[p]) {
                    idx.keys.remove(&key);
                }
            }
            for pos in idx.keys.values_mut() {
                *pos -= removidas.partition_point(|&r| r < *pos);
            }
        }
        if let Some(pk) = &mut self.pk {
            for &p in &removidas {
                if let Some(key) = IndexKey::stored(&self.rows[p][pk.col]) {
                    pk.remove(&key);
                }
            }
            pk.shift_after_delete(&removidas);
        }
        let mut i = 0;
        self.rows.retain(|_| {
            let keep = removidas.binary_search(&i).is_err();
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
}

impl Database {
    /// Cria um banco com o schema `public`.
    pub fn new() -> Self {
        let mut schemas = BTreeMap::new();
        schemas.insert("public".to_owned(), Schema::default());
        Self {
            schemas,
            version: 0,
        }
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
    pub fn drop_tables(
        &mut self,
        names: &[TableName],
        search_path: &[String],
        if_exists: bool,
    ) -> Result<()> {
        let mut alvos = Vec::with_capacity(names.len());
        for name in names {
            match self.locate(name, search_path) {
                Ok(lugar) => alvos.push(lugar),
                Err(e) if if_exists && e.code() == sqlstate::UNDEFINED_TABLE => {}
                Err(e) => return Err(e),
            }
        }
        for (schema, table) in alvos {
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
        instante: i64,
    ) -> Result<()> {
        let (schema, table) = self.locate(name, search_path)?;
        let mut ocupados = nomes_do_schema(&self.schemas[&schema]);
        let mut tabela = self.schemas[&schema].tables[&table].clone();
        for op in ops {
            match op {
                AlterOp::AddUnique(spec) => {
                    adicionar_uniques(&mut tabela, &mut ocupados, std::slice::from_ref(&spec))?;
                }
                AlterOp::AddColumn {
                    mut column,
                    if_not_exists,
                } => {
                    if let Some(ColumnDefault::Valor(v)) = column.default.take() {
                        column.default = Some(ColumnDefault::Valor(v.coerce_to(column.ty)?));
                    }
                    if tabela.column_index(&column.name).is_some() {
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
                        return Err(if tabela.pk_column().is_some() {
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
                    let preenchimento = match &column.default {
                        None => Value::Null,
                        Some(ColumnDefault::Valor(v)) => v.clone(),
                        Some(ColumnDefault::Agora) => agora_para(column.ty, instante)?,
                    };
                    if column.not_null && preenchimento.is_null() && !tabela.rows().is_empty() {
                        return Err(Error::new(
                            sqlstate::NOT_NULL_VIOLATION,
                            format!(
                                "column \"{}\" of relation \"{}\" contains null values",
                                column.name,
                                name.display()
                            ),
                        ));
                    }
                    tabela.add_column(column, preenchimento);
                }
            }
        }
        self.schemas
            .get_mut(&schema)
            .expect("schema localizado")
            .tables
            .insert(table, tabela);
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
        Ok(())
    }

    /// Cria uma tabela. Sem schema explícito, usa o primeiro schema existente de `search_path`.
    pub fn create_table(
        &mut self,
        name: &TableName,
        columns: Vec<Column>,
        uniques: &[UniqueSpec],
        if_not_exists: bool,
        search_path: &[String],
    ) -> Result<()> {
        let mut columns = columns;
        for col in &mut columns {
            if let Some(default) = col.default.take() {
                col.default = Some(match default {
                    ColumnDefault::Valor(v) => ColumnDefault::Valor(v.coerce_to(col.ty)?),
                    ColumnDefault::Agora => {
                        agora_para(col.ty, 0)?;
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
        if nomes_do_schema(schema).contains(&name.name) {
            return Err(relacao_existe(&name.name));
        }
        let mut tabela = Table::new(name.name.clone(), columns);
        let mut ocupados = nomes_do_schema(schema);
        ocupados.insert(name.name.clone());
        adicionar_uniques(&mut tabela, &mut ocupados, uniques)?;
        schema.tables.insert(name.name.clone(), tabela);
        Ok(())
    }

    /// `CREATE [UNIQUE] INDEX`. Sem nome, o nome vem do padrão do Postgres (`tabela_colunas_idx`).
    pub fn create_index(
        &mut self,
        table: &TableName,
        search_path: &[String],
        name: Option<String>,
        columns: &[String],
        unique: bool,
        if_not_exists: bool,
    ) -> Result<()> {
        let (schema, tname) = self.locate(table, search_path)?;
        let sc = &self.schemas[&schema];
        let tabela = &sc.tables[&tname];
        let cols = colunas_do_indice(tabela, columns)?;
        let ocupados = nomes_do_schema(sc);
        let nome = match name {
            Some(n) if ocupados.contains(&n) => {
                return if if_not_exists {
                    Ok(())
                } else {
                    Err(relacao_existe(&n))
                };
            }
            Some(n) => n,
            None => nome_livre(&format!("{tname}_{}_idx", columns.join("_")), &ocupados),
        };
        let idx = construir_indice(tabela, nome, cols, unique)?;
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
        let mut alvos = Vec::new();
        for nome in names {
            let achado = search_path
                .iter()
                .filter_map(|s| self.schemas.get(s).map(|sc| (s, sc)))
                .find_map(|(s, sc)| {
                    sc.tables
                        .iter()
                        .find(|(_, t)| t.indexes.iter().any(|i| &i.name == nome))
                        .map(|(tn, _)| (s.clone(), tn.clone()))
                });
            match achado {
                Some((s, t)) => alvos.push((s, t, nome.clone())),
                None if if_exists => {}
                None => {
                    return Err(Error::new(
                        sqlstate::UNDEFINED_OBJECT,
                        format!("index \"{nome}\" does not exist"),
                    ));
                }
            }
        }
        for (s, t, nome) in alvos {
            if let Some(tabela) = self
                .schemas
                .get_mut(&s)
                .and_then(|sc| sc.tables.get_mut(&t))
            {
                tabela.indexes.retain(|i| i.name != nome);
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
        let colunas = vec![
            Column::new("table_catalog", DataType::Text, false),
            Column::new("table_schema", DataType::Text, false),
            Column::new("table_name", DataType::Text, false),
            Column::new("table_type", DataType::Text, false),
        ];
        let linhas = self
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
        Table::com_linhas("tables", colunas, linhas)
    }

    fn info_columns(&self, database: &str) -> Table {
        let colunas = vec![
            Column::new("table_catalog", DataType::Text, false),
            Column::new("table_schema", DataType::Text, false),
            Column::new("table_name", DataType::Text, false),
            Column::new("column_name", DataType::Text, false),
            Column::new("ordinal_position", DataType::Int4, false),
            Column::new("is_nullable", DataType::Text, false),
            Column::new("data_type", DataType::Text, false),
        ];
        let mut linhas = Vec::new();
        for (s, sc) in &self.schemas {
            for (t, tabela) in &sc.tables {
                for (i, c) in tabela.columns.iter().enumerate() {
                    linhas.push(vec![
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
        Table::com_linhas("columns", colunas, linhas)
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

fn relacao_existe(nome: &str) -> Error {
    Error::new(
        sqlstate::DUPLICATE_TABLE,
        format!("relation \"{nome}\" already exists"),
    )
}

/// Nomes de tabelas e de índices do schema: eles dividem o mesmo espaço de nomes.
fn nomes_do_schema(schema: &Schema) -> HashSet<String> {
    let mut nomes = HashSet::new();
    for (nome, tabela) in &schema.tables {
        nomes.insert(nome.clone());
        nomes.extend(tabela.indexes.iter().map(|i| i.name.clone()));
    }
    nomes
}

/// `base`, ou `base1`, `base2`... quando `base` já está ocupado.
fn nome_livre(base: &str, ocupados: &HashSet<String>) -> String {
    if !ocupados.contains(base) {
        return base.to_owned();
    }
    (1..)
        .map(|n| format!("{base}{n}"))
        .find(|c| !ocupados.contains(c))
        .expect("sempre há um nome livre")
}

fn colunas_do_indice(tabela: &Table, nomes: &[String]) -> Result<Vec<usize>> {
    nomes
        .iter()
        .map(|n| {
            tabela.column_index(n).ok_or_else(|| {
                Error::new(
                    sqlstate::UNDEFINED_COLUMN,
                    format!("column \"{n}\" does not exist"),
                )
            })
        })
        .collect()
}

/// Constrói um índice sobre uma tabela já existente. Com `unique`, confere as linhas atuais.
fn construir_indice(tabela: &Table, nome: String, cols: Vec<usize>, unique: bool) -> Result<Index> {
    let mut idx = Index {
        name: nome,
        cols,
        unique,
        keys: HashMap::new(),
    };
    if unique {
        for (p, row) in tabela.rows.iter().enumerate() {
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
fn adicionar_uniques(
    tabela: &mut Table,
    ocupados: &mut HashSet<String>,
    specs: &[UniqueSpec],
) -> Result<()> {
    for spec in specs {
        let cols = colunas_do_indice(tabela, &spec.columns)?;
        let nome = match &spec.name {
            Some(n) if ocupados.contains(n) => return Err(relacao_existe(n)),
            Some(n) => n.clone(),
            None => nome_livre(
                &format!("{}_{}_key", tabela.name, spec.columns.join("_")),
                ocupados,
            ),
        };
        let idx = construir_indice(tabela, nome.clone(), cols, true)?;
        tabela.add_index(idx);
        ocupados.insert(nome);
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
    fn esperado(table: &Table) -> HashMap<IndexKey, usize> {
        let col = table.pk_column().expect("tabela com chave");
        table
            .rows()
            .iter()
            .enumerate()
            .filter_map(|(pos, row)| IndexKey::stored(&row[col]).map(|k| (k, pos)))
            .collect()
    }

    #[test]
    fn delete_no_meio_mantem_ordem_e_indice() {
        let mut db = Database::new();
        let mut pk = Column::new("id", DataType::Int4, true);
        pk.primary_key = true;
        let cols = vec![pk, Column::new("n", DataType::Text, false)];
        db.create_table(
            &TableName::unqualified("t"),
            cols,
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
        assert_eq!(t.pk_entries(), esperado(t));
        assert_eq!(t.pk_lookup(&IndexKey::Int(2)), None);
        assert_eq!(t.pk_lookup(&IndexKey::Int(6)), Some(3));

        t.delete(&[]);
        assert_eq!(t.rows().len(), 4);
    }

    #[test]
    fn replace_troca_chaves_sem_colidir_e_mantem_o_indice() {
        let mut db = Database::new();
        let mut pk = Column::new("id", DataType::Int4, true);
        pk.primary_key = true;
        let cols = vec![pk, Column::new("n", DataType::Text, false)];
        db.create_table(
            &TableName::unqualified("t"),
            cols,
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
        assert_eq!(t.pk_entries(), esperado(t));
        assert_eq!(t.pk_lookup(&IndexKey::Int(1)), Some(1));
        assert_eq!(t.pk_lookup(&IndexKey::Int(2)), Some(0));
    }

    #[test]
    fn indice_da_chave_acompanha_cada_append() {
        let mut db = Database::new();
        let mut pk = Column::new("id", DataType::Int4, true);
        pk.primary_key = true;
        let cols = vec![pk, Column::new("n", DataType::Text, false)];
        db.create_table(
            &TableName::unqualified("t"),
            cols,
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
        assert_eq!(t.pk_entries(), esperado(t));
        t.append(vec![vec![Value::Int4(30), Value::Null]]);
        assert_eq!(t.pk_entries(), esperado(t));
        assert_eq!(t.pk_lookup(&IndexKey::Int(20)), Some(1));
        assert_eq!(t.pk_lookup(&IndexKey::Int(99)), None);
    }
}
