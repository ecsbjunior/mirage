use std::collections::BTreeMap;

use crate::catalog::Database;
use crate::error::{Error, Result, sqlstate};

/// Versão anunciada pelo servidor. Deve bater com a major do Postgres usado na fidelidade.
pub const SERVER_VERSION: &str = "17.0";

/// Estado de uma sessão: `search_path`, nome do banco e parâmetros de configuração (GUCs).
///
/// Cada conexão (por exemplo, cada instância `Mirage` no Node) tem a sua,
/// então mudar o `search_path` ou um GUC em uma sessão não afeta as outras.
#[derive(Debug, Clone)]
pub struct Session {
    search_path: Vec<String>,
    database: String,
    gucs: BTreeMap<&'static str, String>,
    /// Transação aberta: cópia privada do banco, tirada no `BEGIN`.
    tx: Option<Transaction>,
    /// Instante do comando em execução (`now()` e `DEFAULT now()`), em microssegundos.
    instante: i64,
}

/// Transação aberta de uma sessão. Os comandos rodam sobre `db`, a cópia do `BEGIN`.
#[derive(Debug, Clone)]
pub struct Transaction {
    pub(crate) db: Database,
    /// Versão do banco compartilhado quando a transação começou.
    pub(crate) base_version: u64,
    /// Erro dentro da transação: os comandos seguintes falham até `ROLLBACK`.
    pub(crate) failed: bool,
}

/// GUCs conhecidos e seus valores padrão. `search_path` tem tratamento próprio.
const DEFAULT_GUCS: &[(&str, &str)] = &[
    ("application_name", ""),
    ("client_encoding", "UTF8"),
    ("server_encoding", "UTF8"),
    ("server_version", SERVER_VERSION),
    ("DateStyle", "ISO, MDY"),
    ("TimeZone", "UTC"),
    ("extra_float_digits", "1"),
    ("statement_timeout", "0"),
    ("integer_datetimes", "on"),
    ("standard_conforming_strings", "on"),
    ("is_superuser", "on"),
];

impl Session {
    /// Sessão nova, com `search_path` igual a `public` e banco `mirage`.
    pub fn new() -> Self {
        Self {
            search_path: vec!["public".to_owned()],
            database: "mirage".to_owned(),
            gucs: DEFAULT_GUCS
                .iter()
                .map(|(k, v)| (*k, (*v).to_owned()))
                .collect(),
            tx: None,
            instante: 0,
        }
    }

    /// Instante do comando em execução: `now()` devolve sempre este valor dentro dele.
    pub fn instante(&self) -> i64 {
        self.instante
    }

    pub(crate) fn set_instante(&mut self, instante: i64) {
        self.instante = instante;
    }

    /// Há transação aberta nesta sessão.
    pub fn in_transaction(&self) -> bool {
        self.tx.is_some()
    }

    /// O banco que esta sessão enxerga: a cópia da transação, se houver; senão, o compartilhado.
    pub(crate) fn visible<'a>(&'a self, shared: &'a Database) -> &'a Database {
        self.tx.as_ref().map_or(shared, |t| &t.db)
    }

    pub(crate) fn take_transaction(&mut self) -> Option<Transaction> {
        self.tx.take()
    }

    pub(crate) fn put_transaction(&mut self, tx: Transaction) {
        self.tx = Some(tx);
    }

    pub fn search_path(&self) -> &[String] {
        &self.search_path
    }

    pub fn set_search_path(&mut self, path: Vec<String>) {
        self.search_path = path;
    }

    pub fn database(&self) -> &str {
        &self.database
    }

    pub fn set_database(&mut self, name: impl Into<String>) {
        self.database = name.into();
    }

    /// Valor de um GUC. Nomes são comparados sem diferenciar maiúsculas.
    pub fn guc(&self, name: &str) -> Result<String> {
        if name == "search_path" {
            return Ok(self.search_path.join(", "));
        }
        self.gucs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.clone())
            .ok_or_else(|| unknown_guc(name))
    }

    /// Fuso da sessão (`TimeZone`). Sempre um nome válido, porque `set_guc` confere.
    pub fn fuso(&self) -> chrono_tz::Tz {
        self.gucs
            .get("TimeZone")
            .and_then(|v| crate::datetime::fuso_por_nome(v))
            .unwrap_or(chrono_tz::UTC)
    }

    /// Define um GUC. `client_encoding` só aceita UTF8.
    pub fn set_guc(&mut self, name: &str, value: &str) -> Result<()> {
        if name == "search_path" {
            self.search_path = value
                .split(',')
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect();
            return Ok(());
        }
        let key = self
            .gucs
            .keys()
            .copied()
            .find(|k| k.eq_ignore_ascii_case(name))
            .ok_or_else(|| unknown_guc(name))?;
        if key == "client_encoding"
            && !value.eq_ignore_ascii_case("utf8")
            && !value.eq_ignore_ascii_case("utf-8")
        {
            return Err(Error::new(
                sqlstate::FEATURE_NOT_SUPPORTED,
                format!("client_encoding {value} is not supported; only UTF8"),
            ));
        }
        // TimeZone: o nome tem de existir, e é guardado na forma canônica do banco de fusos.
        let value = if key == "TimeZone" {
            crate::datetime::fuso_por_nome(value)
                .ok_or_else(|| {
                    Error::new(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        format!("invalid value for parameter \"TimeZone\": \"{value}\""),
                    )
                })?
                .name()
                .to_owned()
        } else {
            value.to_owned()
        };
        self.gucs.insert(key, value);
        Ok(())
    }
}

fn unknown_guc(name: &str) -> Error {
    Error::new(
        sqlstate::UNDEFINED_OBJECT,
        format!("unrecognized configuration parameter \"{name}\""),
    )
}

impl Default for Session {
    fn default() -> Self {
        Self::new()
    }
}
