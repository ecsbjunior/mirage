use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};

use crate::error::{Error, Result, sqlstate};
use crate::index::{IndexKey, PkIndex};
use crate::plan::{Acao, AlterOp, Expr, ForeignKeySpec, UniqueSpec};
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
    /// Chaves estrangeiras desta tabela (ela é a filha).
    fks: Vec<ChaveEstrangeira>,
}

/// Depois de tirar a coluna `idx` da tabela pai, as posições da pai que vêm depois se deslocam.
fn remapear_pai(fk: &mut ChaveEstrangeira, idx: usize) {
    for c in &mut fk.colunas_pai {
        if *c > idx {
            *c -= 1;
        }
    }
}

/// Chave estrangeira guardada na tabela filha. As colunas são posições; a tabela pai é
/// guardada por nome, porque o catálogo não tem renomeação.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChaveEstrangeira {
    pub nome: String,
    pub colunas: Vec<usize>,
    pub pai_schema: String,
    pub pai_tabela: String,
    /// Colunas da tabela pai, na mesma ordem de `colunas`.
    pub colunas_pai: Vec<usize>,
    pub ao_apagar: Acao,
}

fn mesmas_colunas(a: &[usize], b: &[usize]) -> bool {
    a.len() == b.len() && a.iter().all(|x| b.contains(x))
}

/// Confere uma chave estrangeira pedida contra a tabela filha e a pai, e monta a chave.
fn validar_fk(
    filha: &Table,
    spec: &ForeignKeySpec,
    pai: &Table,
    pai_schema: &str,
    pai_tabela: &str,
) -> Result<ChaveEstrangeira> {
    let nome = spec
        .name
        .clone()
        .unwrap_or_else(|| format!("{}_{}_fkey", filha.name, spec.columns.join("_")));
    let inexistente = |n: &str| {
        Error::new(
            sqlstate::UNDEFINED_COLUMN,
            format!(
                "column \"{n}\" referenced in foreign key constraint \"{nome}\" does not exist"
            ),
        )
    };
    let colunas = spec
        .columns
        .iter()
        .map(|n| filha.column_index(n).ok_or_else(|| inexistente(n)))
        .collect::<Result<Vec<_>>>()?;
    let nomes_pai: Vec<String> = match &spec.ref_columns {
        Some(c) => c.clone(),
        None => match pai.pk_column() {
            Some(p) => vec![pai.columns[p].name.clone()],
            None => {
                return Err(Error::new(
                    sqlstate::INVALID_FOREIGN_KEY,
                    format!("there is no primary key for referenced table \"{pai_tabela}\""),
                ));
            }
        },
    };
    let colunas_pai = nomes_pai
        .iter()
        .map(|n| pai.column_index(n).ok_or_else(|| inexistente(n)))
        .collect::<Result<Vec<_>>>()?;
    if colunas.len() != colunas_pai.len() {
        return Err(Error::new(
            sqlstate::INVALID_FOREIGN_KEY,
            "number of referencing and referenced columns for foreign key disagree",
        ));
    }
    for (c, p) in colunas.iter().zip(&colunas_pai) {
        if !crate::prepare::compatible(filha.columns[*c].ty, pai.columns[*p].ty) {
            return Err(Error::new(
                sqlstate::DATATYPE_MISMATCH,
                format!("foreign key constraint \"{nome}\" cannot be implemented"),
            ));
        }
    }
    if !pai.tem_unicidade(&colunas_pai) {
        return Err(Error::new(
            sqlstate::INVALID_FOREIGN_KEY,
            format!(
                "there is no unique constraint matching given keys for referenced table \"{pai_tabela}\""
            ),
        ));
    }
    Ok(ChaveEstrangeira {
        nome,
        colunas,
        pai_schema: pai_schema.to_owned(),
        pai_tabela: pai_tabela.to_owned(),
        colunas_pai,
        ao_apagar: spec.on_delete,
    })
}

/// Cada linha da filha com valores não nulos na chave tem de achar a linha no pai.
fn verificar_linhas(filha: &Table, fk: &ChaveEstrangeira, pai: &Table) -> Result<()> {
    for row in filha.rows() {
        let valores: Vec<Value> = fk.colunas.iter().map(|&c| row[c].clone()).collect();
        if valores.iter().any(Value::is_null) {
            continue;
        }
        if !pai.contem(&fk.colunas_pai, &valores) {
            return Err(violacao_insercao(&filha.name, &fk.nome));
        }
    }
    Ok(())
}

/// Igualdade de chave entre valores de tipos inteiros diferentes (int4 aponta para int8).
pub(crate) fn mesma_chave(a: &Value, b: &Value) -> bool {
    match (IndexKey::stored(a), IndexKey::stored(b)) {
        (Some(x), Some(y)) => x == y,
        _ => false,
    }
}

/// Violação do lado do pai: DELETE ou UPDATE de chave que a filha ainda referencia.
pub(crate) fn violacao_restricao(pai: &str, nome: &str, filha: &str) -> Error {
    Error::new(
        sqlstate::FOREIGN_KEY_VIOLATION,
        format!(
            "update or delete on table \"{pai}\" violates foreign key constraint \"{nome}\" on table \"{filha}\""
        ),
    )
}

/// Violação do lado da filha: INSERT ou UPDATE com valor que não existe no pai.
pub(crate) fn violacao_insercao(filha: &str, nome: &str) -> Error {
    Error::new(
        sqlstate::FOREIGN_KEY_VIOLATION,
        format!("insert or update on table \"{filha}\" violates foreign key constraint \"{nome}\""),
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
    fn menciona_coluna(&self, nome: &str) -> bool {
        let Some((pred, _)) = &self.pred else {
            return false;
        };
        let mut copia = pred.clone();
        let mut achou = false;
        crate::plan::visit_mut(&mut copia, &mut |e| {
            if let Expr::Column(c) = e
                && c == nome
            {
                achou = true;
            }
        });
        achou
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
    pub(crate) fn contem(&self, cols: &[usize], valores: &[Value]) -> bool {
        if let [c] = cols
            && self.pk_column() == Some(*c)
        {
            return IndexKey::stored(&valores[0]).is_some_and(|k| self.pk_lookup(&k).is_some());
        }
        if let Some(idx) = self
            .indexes
            .iter()
            .find(|i| i.unique && i.pred.is_none() && mesmas_colunas(&i.cols, cols))
        {
            let chave: Option<Vec<IndexKey>> = idx
                .cols
                .iter()
                .map(|c| {
                    let p = cols.iter().position(|x| x == c)?;
                    IndexKey::stored(&valores[p])
                })
                .collect();
            return chave.is_some_and(|k| idx.holds(&k).is_some());
        }
        self.rows.iter().any(|r| {
            cols.iter()
                .zip(valores)
                .all(|(c, v)| mesma_chave(&r[*c], v))
        })
    }

    /// Posição da linha com estes valores nas colunas `cols`, pela chave primária ou por um
    /// índice único com exatamente essas colunas. Valor nulo nunca casa.
    pub(crate) fn posicao_de(&self, cols: &[usize], valores: &[Value]) -> Option<usize> {
        if let [c] = cols
            && self.pk_column() == Some(*c)
        {
            return IndexKey::stored(&valores[0]).and_then(|k| self.pk_lookup(&k));
        }
        let idx = self
            .indexes
            .iter()
            .find(|i| i.unique && i.pred.is_none() && mesmas_colunas(&i.cols, cols))?;
        let chave: Option<Vec<IndexKey>> = idx
            .cols
            .iter()
            .map(|c| {
                let p = cols.iter().position(|x| x == c)?;
                IndexKey::stored(&valores[p])
            })
            .collect();
        idx.holds(&chave?)
    }

    /// Posição da linha que conflita com `row` em alguma chave única (chave primária ou índice).
    pub(crate) fn posicao_qualquer(&self, row: &[Value]) -> Option<usize> {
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
    pub(crate) fn tem_unicidade(&self, cols: &[usize]) -> bool {
        self.pk_column().is_some_and(|p| mesmas_colunas(&[p], cols))
            || self
                .indexes
                .iter()
                .any(|i| i.unique && i.pred.is_none() && mesmas_colunas(&i.cols, cols))
    }

    /// Chaves estrangeiras desta tabela (ela é a filha).
    pub fn fks(&self) -> &[ChaveEstrangeira] {
        &self.fks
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
    pub(crate) fn derivada(columns: Vec<Column>, rows: Vec<Vec<Value>>) -> Table {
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

    /// Acrescenta uma coluna no fim. As linhas existentes recebem `preenchimento`.
    /// Tira a coluna `idx`. Caem junto os índices (e o predicado parcial) que usam a coluna, a
    /// chave primária se ela for a chave, e as chaves estrangeiras da tabela que a usam. As
    /// posições que vêm depois são deslocadas. Como no PostgreSQL.
    pub(crate) fn drop_column(&mut self, idx: usize) {
        let nome = self.columns[idx].name.clone();
        self.indexes
            .retain(|i| !i.cols.contains(&idx) && !i.menciona_coluna(&nome));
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
        self.fks.retain(|fk| !fk.colunas.contains(&idx));
        for fk in &mut self.fks {
            for c in &mut fk.colunas {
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
        let colunas = self.columns.clone();
        for i in &mut self.indexes {
            if let Some((_, cols)) = &mut i.pred {
                *cols = colunas.clone();
            }
        }
    }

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
    /// Tabelas derivadas materializadas no comando em curso (schema `DERIVADA_SCHEMA`). Somem
    /// ao fim do comando; ver `derivada.rs`.
    derivadas: BTreeMap<String, Table>,
}

/// Schema reservado das tabelas derivadas do comando em curso. Não aparece no catálogo.
pub(crate) const DERIVADA_SCHEMA: &str = "$derivada";

impl Database {
    /// Cria um banco com o schema `public`.
    pub fn new() -> Self {
        let mut schemas = BTreeMap::new();
        schemas.insert("public".to_owned(), Schema::default());
        Self {
            schemas,
            version: 0,
            derivadas: BTreeMap::new(),
        }
    }

    /// Registra uma tabela derivada materializada e devolve o nome que a consulta deve usar.
    pub(crate) fn registrar_derivada(&mut self, tabela: Table) -> TableName {
        let nome = format!("d{}", self.derivadas.len() + 1);
        let mut tabela = tabela;
        tabela.name = nome.clone();
        self.derivadas.insert(nome.clone(), tabela);
        TableName {
            schema: Some(DERIVADA_SCHEMA.to_owned()),
            name: nome,
        }
    }

    /// Descarta as tabelas derivadas do comando.
    pub(crate) fn limpar_derivadas(&mut self) {
        self.derivadas.clear();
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
    pub(crate) fn tabela_em(&self, schema: &str, tabela: &str) -> Option<&Table> {
        self.schemas.get(schema)?.tables.get(tabela)
    }

    pub(crate) fn tabela_em_mut(&mut self, schema: &str, tabela: &str) -> Option<&mut Table> {
        self.schemas.get_mut(schema)?.tables.get_mut(tabela)
    }

    /// Chaves estrangeiras de outras tabelas que apontam para esta: (schema da filha, tabela
    /// da filha, chave).
    pub(crate) fn referencias_a(
        &self,
        schema: &str,
        tabela: &str,
    ) -> Vec<(String, String, ChaveEstrangeira)> {
        let mut out = Vec::new();
        for (s, sc) in &self.schemas {
            for (t, tb) in &sc.tables {
                for fk in &tb.fks {
                    if fk.pai_schema == schema && fk.pai_tabela == tabela {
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
        let mut alvos = Vec::with_capacity(names.len());
        for name in names {
            match self.locate(name, search_path) {
                Ok(lugar) => alvos.push(lugar),
                Err(e) if if_exists && e.code() == sqlstate::UNDEFINED_TABLE => {}
                Err(e) => return Err(e),
            }
        }
        // Tabelas de fora do conjunto que apontam para as que saem: erro, ou (CASCADE) a chave
        // delas some junto. Tudo é conferido antes de mexer em qualquer tabela.
        let mut sai_chave: Vec<(String, String, String, String, String)> = Vec::new();
        for (schema, table) in &alvos {
            for (cs, ct, fk) in self.referencias_a(schema, table) {
                if alvos.contains(&(cs.clone(), ct.clone())) {
                    continue;
                }
                if !cascade {
                    return Err(Error::new(
                        sqlstate::DEPENDENT_OBJECTS_STILL_EXIST,
                        format!(
                            "cannot drop table {table} because other objects depend on it: constraint \"{}\" on table \"{ct}\"",
                            fk.nome
                        ),
                    ));
                }
                sai_chave.push((cs, ct, fk.nome, schema.clone(), table.clone()));
            }
        }
        for (cs, ct, nome, ps, pt) in sai_chave {
            if let Some(t) = self
                .schemas
                .get_mut(&cs)
                .and_then(|s| s.tables.get_mut(&ct))
            {
                t.fks
                    .retain(|f| !(f.nome == nome && f.pai_schema == ps && f.pai_tabela == pt));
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
        let mut pendentes: BTreeMap<(String, String), Vec<ChaveEstrangeira>> = BTreeMap::new();
        for op in ops {
            match op {
                AlterOp::AddUnique(spec) => {
                    adicionar_uniques(&mut tabela, &mut ocupados, std::slice::from_ref(&spec))?;
                }
                AlterOp::AddForeignKey(spec) => {
                    let propria = spec.ref_table.name == table
                        && spec.ref_table.schema.as_deref().is_none_or(|s| s == schema);
                    let (ps, pt) = if propria {
                        (schema.clone(), table.clone())
                    } else {
                        self.locate(&spec.ref_table, search_path)?
                    };
                    let copia;
                    let pai: &Table = if propria {
                        copia = tabela.clone();
                        &copia
                    } else {
                        &self.schemas[&ps].tables[&pt]
                    };
                    let chave = validar_fk(&tabela, &spec, pai, &ps, &pt)?;
                    verificar_linhas(&tabela, &chave, pai)?;
                    tabela.fks.push(chave);
                }
                AlterOp::DropColumn {
                    name: nome_coluna,
                    if_exists,
                    cascade,
                } => {
                    let Some(idx) = tabela.column_index(&nome_coluna) else {
                        if if_exists {
                            continue;
                        }
                        return Err(Error::new(
                            sqlstate::UNDEFINED_COLUMN,
                            format!(
                                "column \"{nome_coluna}\" of relation \"{}\" does not exist",
                                name.display()
                            ),
                        ));
                    };
                    // Chave que aponta para a coluna: a que usa a coluna como pai.
                    let aponta = |fk: &ChaveEstrangeira| {
                        fk.pai_schema == schema
                            && fk.pai_tabela == table
                            && fk.colunas_pai.contains(&idx)
                    };
                    // Tabelas de fora que têm chave para esta. A lista de chaves delas é copiada em
                    // `pendentes` e só volta ao catálogo no fim, então um erro no meio não deixa nada
                    // alterado (inclusive numa ALTER com várias operações).
                    let mut dependentes: Vec<(String, String)> = Vec::new();
                    let mut bloqueia = false;
                    for (s, sc) in &self.schemas {
                        for (t, tb) in &sc.tables {
                            if s == &schema && t == &table {
                                continue;
                            }
                            let fks = pendentes.get(&(s.clone(), t.clone())).unwrap_or(&tb.fks);
                            if fks
                                .iter()
                                .any(|fk| fk.pai_schema == schema && fk.pai_tabela == table)
                            {
                                dependentes.push((s.clone(), t.clone()));
                                bloqueia |= fks.iter().any(&aponta);
                            }
                        }
                    }
                    let proprias_bloqueiam = tabela
                        .fks
                        .iter()
                        .any(|fk| aponta(fk) && !fk.colunas.contains(&idx));
                    if (bloqueia || proprias_bloqueiam) && !cascade {
                        return Err(Error::new(
                            sqlstate::DEPENDENT_OBJECTS_STILL_EXIST,
                            format!(
                                "cannot drop column {nome_coluna} of table {} because other objects depend on it",
                                name.display()
                            ),
                        ));
                    }
                    for chave in dependentes {
                        let fks = pendentes
                            .entry(chave.clone())
                            .or_insert_with(|| self.schemas[&chave.0].tables[&chave.1].fks.clone());
                        fks.retain(|fk| !aponta(fk));
                        for fk in fks.iter_mut() {
                            if fk.pai_schema == schema && fk.pai_tabela == table {
                                remapear_pai(fk, idx);
                            }
                        }
                    }
                    // Auto-referência: a própria tabela também é pai.
                    tabela.fks.retain(|fk| !aponta(fk));
                    for fk in tabela.fks.iter_mut() {
                        if fk.pai_schema == schema && fk.pai_tabela == table {
                            remapear_pai(fk, idx);
                        }
                    }
                    tabela.drop_column(idx);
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
        for ((s, t), fks) in pendentes {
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
        // CASCADE: chaves de outros schemas que apontavam para o schema removido somem junto.
        for sc in self.schemas.values_mut() {
            for tb in sc.tables.values_mut() {
                tb.fks.retain(|f| f.pai_schema != name);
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
        // Chaves estrangeiras: a tabela pode apontar para si mesma (o pai é a própria tabela nova).
        for spec in fks {
            let propria = spec.ref_table.name == name.name
                && spec
                    .ref_table
                    .schema
                    .as_deref()
                    .is_none_or(|s| s == schema_name);
            let chave = if propria {
                validar_fk(&tabela, spec, &tabela, &schema_name, &name.name)?
            } else {
                let (s, t) = self.locate(&spec.ref_table, search_path)?;
                let pai = &self.schemas[&s].tables[&t];
                validar_fk(&tabela, spec, pai, &s, &t)?
            };
            tabela.fks.push(chave);
        }
        self.schemas
            .get_mut(&schema_name)
            .expect("schema verificado acima")
            .tables
            .insert(name.name.clone(), tabela);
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
        let idx = construir_indice(tabela, nome, cols, unique, predicate)?;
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
        if name.schema.as_deref() == Some(DERIVADA_SCHEMA) {
            return self
                .derivadas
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
fn construir_indice(
    tabela: &Table,
    nome: String,
    cols: Vec<usize>,
    unique: bool,
    predicate: Option<Expr>,
) -> Result<Index> {
    let mut idx = Index {
        name: nome,
        cols,
        unique,
        pred: predicate.map(|e| (e, tabela.columns.clone())),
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
        let idx = construir_indice(tabela, nome.clone(), cols, true, None)?;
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
