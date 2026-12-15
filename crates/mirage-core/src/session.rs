/// Estado de uma sessão: hoje, só o `search_path`.
///
/// Cada conexão (por exemplo, cada instância `Mirage` no Node) tem a sua,
/// então mudar o `search_path` em uma sessão não afeta as outras.
#[derive(Debug, Clone)]
pub struct Session {
    search_path: Vec<String>,
}

impl Session {
    /// Sessão nova, com `search_path` igual a `public`.
    pub fn new() -> Self {
        Self {
            search_path: vec!["public".to_owned()],
        }
    }

    pub fn search_path(&self) -> &[String] {
        &self.search_path
    }

    pub fn set_search_path(&mut self, path: Vec<String>) {
        self.search_path = path;
    }
}

impl Default for Session {
    fn default() -> Self {
        Self::new()
    }
}
