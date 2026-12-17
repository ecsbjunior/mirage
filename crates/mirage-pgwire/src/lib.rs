//! Servidor com o protocolo de rede do PostgreSQL (wire protocol) para o mirage.
//!
//! Cada conexão aceita ganha uma `Session` própria e compartilha o `Database`.

mod extended;
mod simple;
mod values;

use std::collections::HashMap;
use std::fmt::Debug;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex, MutexGuard};

use async_trait::async_trait;
use futures::sink::Sink;
use mirage_core::session::SERVER_VERSION;
use mirage_core::{Database, QueryResult, Session, Statement};
use pgwire::api::auth::{
    ServerParameterProvider, StartupHandler, finish_authentication, protocol_negotiation,
    save_startup_parameters_to_metadata,
};
use pgwire::api::query::{ExtendedQueryHandler, SimpleQueryHandler};
use pgwire::api::{
    ClientInfo, PgWireServerHandlers, PidSecretKeyGenerator, RandomPidSecretKeyGenerator,
};
use pgwire::error::{ErrorInfo, PgWireError, PgWireResult};
use pgwire::messages::{PgWireBackendMessage, PgWireFrontendMessage};
use tokio::net::TcpListener;

/// Estado de uma conexão: banco compartilhado e sessão própria.
#[derive(Clone)]
pub struct Connection {
    db: Arc<Mutex<Database>>,
    session: Arc<Mutex<Session>>,
}

impl Connection {
    pub fn new(db: Arc<Mutex<Database>>) -> Self {
        Self {
            db,
            session: Arc::new(Mutex::new(Session::new())),
        }
    }

    /// Aplica os parâmetros do StartupMessage à sessão:
    /// `database`, `application_name` e `options=-c nome=valor`.
    fn apply_startup(&self, metadata: &HashMap<String, String>) -> PgWireResult<()> {
        let mut session = self.session.lock().expect("sessão envenenada");
        let user = metadata.get("user").cloned().unwrap_or_default();
        let database = metadata.get("database").cloned().unwrap_or(user);
        if !database.is_empty() {
            session.set_database(database);
        }
        if let Some(app) = metadata.get("application_name") {
            session.set_guc("application_name", app).map_err(to_pg)?;
        }
        if let Some(options) = metadata.get("options") {
            let mut tokens = options.split_whitespace();
            while let Some(tok) = tokens.next() {
                if tok == "-c" {
                    let Some(assign) = tokens.next() else { break };
                    if let Some((name, value)) = assign.split_once('=') {
                        session.set_guc(name, value).map_err(to_pg)?;
                    }
                }
            }
        }
        Ok(())
    }
}

#[async_trait]
impl StartupHandler for Connection {
    async fn on_startup<C>(
        &self,
        client: &mut C,
        message: PgWireFrontendMessage,
    ) -> PgWireResult<()>
    where
        C: ClientInfo + Sink<PgWireBackendMessage> + Unpin + Send + Sync,
        C::Error: Debug,
        PgWireError: From<<C as Sink<PgWireBackendMessage>>::Error>,
    {
        // Fluxo do NoopStartupHandler do pgwire, trocando só o provedor de parâmetros.
        if let PgWireFrontendMessage::Startup(ref startup) = message {
            protocol_negotiation(client, startup).await?;
            save_startup_parameters_to_metadata(client, startup);
            let (pid, secret) = RandomPidSecretKeyGenerator::default().generate(client);
            client.set_pid_and_secret_key(pid, secret);
            self.apply_startup(client.metadata())?;
            // finish_authentication envia AuthenticationOk, ParameterStatus,
            // BackendKeyData e ReadyForQuery, e muda o estado da conexão.
            finish_authentication(client, &MirageParameters).await?;
        }
        Ok(())
    }
}

impl Connection {
    fn lock_db(&self) -> MutexGuard<'_, Database> {
        self.db.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn lock_session(&self) -> MutexGuard<'_, Session> {
        self.session.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Executa um comando. Um pânico no core vira `XX000` e não derruba a conexão.
    pub(crate) fn run(&self, plan: Statement) -> Result<QueryResult, mirage_core::Error> {
        let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| {
            let mut db = self.lock_db();
            let mut session = self.lock_session();
            mirage_core::execute(&mut db, &mut session, plan)
        }));
        outcome.unwrap_or_else(|_| Err(mirage_core::Error::new("XX000", "erro interno no mirage")))
    }
}

impl PgWireServerHandlers for Connection {
    fn startup_handler(&self) -> Arc<impl StartupHandler> {
        Arc::new(self.clone())
    }

    fn extended_query_handler(&self) -> Arc<impl ExtendedQueryHandler> {
        Arc::new(self.clone())
    }

    fn simple_query_handler(&self) -> Arc<impl SimpleQueryHandler> {
        Arc::new(self.clone())
    }
}

/// Parâmetros de servidor enviados no startup (ADR 0002, §6).
struct MirageParameters;

impl ServerParameterProvider for MirageParameters {
    fn server_parameters<C>(&self, _client: &C) -> Option<HashMap<String, String>>
    where
        C: ClientInfo,
    {
        Some(
            [
                ("server_version", SERVER_VERSION),
                ("server_encoding", "UTF8"),
                ("client_encoding", "UTF8"),
                ("DateStyle", "ISO, MDY"),
                ("integer_datetimes", "on"),
                ("standard_conforming_strings", "on"),
                ("TimeZone", "UTC"),
                ("is_superuser", "on"),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect(),
        )
    }
}

fn to_pg(e: mirage_core::Error) -> PgWireError {
    PgWireError::UserError(Box::new(ErrorInfo::new(
        "FATAL".to_owned(),
        e.code().to_owned(),
        e.message().to_owned(),
    )))
}

/// Aceita conexões em `listener` e atende cada uma em uma tarefa própria.
///
/// As conexões ficam num `JoinSet`: quem cancela esta future (por exemplo com `abort`)
/// também encerra as conexões abertas.
pub async fn serve(listener: TcpListener, db: Arc<Mutex<Database>>) -> std::io::Result<()> {
    let mut connections = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            accepts = listener.accept() => {
                let (socket, _addr) = accepts?;
                let conn = Connection::new(db.clone());
                connections.spawn(async move {
                    let _ = pgwire::tokio::process_socket(socket, None, conn).await;
                });
            }
            // Remove as conexões que já terminaram, para o conjunto não crescer sem limite.
            Some(_) = connections.join_next(), if !connections.is_empty() => {}
        }
    }
}

/// OID do protocolo e `typlen` de um tipo do mirage. Usado por quem descreve colunas sem
/// passar pelo protocolo (por exemplo, o binding Node).
pub fn type_oid(ty: mirage_core::DataType) -> (u32, i16) {
    let (pg, size) = values::pg_type(ty);
    (pg.oid(), size)
}
