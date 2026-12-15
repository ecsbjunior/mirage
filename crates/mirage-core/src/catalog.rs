use std::collections::BTreeMap;

use crate::error::{Error, Result, sqlstate};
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
    /// Valor de `DEFAULT`, já convertido para o tipo da coluna.
    pub default: Option<Value>,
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

/// Tabela com suas linhas. As linhas ficam na ordem de inserção.
#[derive(Debug, Clone)]
pub struct Table {
    pub name: String,
    pub columns: Vec<Column>,
    rows: Vec<Vec<Value>>,
}

impl Table {
    fn new(name: String, columns: Vec<Column>) -> Self {
        Self {
            name,
            columns,
            rows: Vec::new(),
        }
    }

    pub fn column_index(&self, name: &str) -> Option<usize> {
        self.columns.iter().position(|c| c.name == name)
    }

    pub fn rows(&self) -> &[Vec<Value>] {
        &self.rows
    }

    /// Acrescenta linhas já validadas, no fim da tabela.
    pub(crate) fn append(&mut self, rows: Vec<Vec<Value>>) {
        self.rows.extend(rows);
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
}

impl Database {
    /// Cria um banco com o schema `public`.
    pub fn new() -> Self {
        let mut schemas = BTreeMap::new();
        schemas.insert("public".to_owned(), Schema::default());
        Self { schemas }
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
        if_not_exists: bool,
        search_path: &[String],
    ) -> Result<()> {
        let mut columns = columns;
        for col in &mut columns {
            if let Some(default) = col.default.take() {
                col.default = Some(default.coerce_to(col.ty)?);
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
        schema
            .tables
            .insert(name.name.clone(), Table::new(name.name.clone(), columns));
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

fn schema_missing(name: &str) -> Error {
    Error::new(
        sqlstate::INVALID_SCHEMA_NAME,
        format!("schema \"{name}\" does not exist"),
    )
}
