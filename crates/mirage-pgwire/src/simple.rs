//! Simple Query: SQL em texto, executado comando a comando.

use async_trait::async_trait;
use futures::sink::Sink;
use pgwire::api::query::SimpleQueryHandler;
use pgwire::api::results::{FieldFormat, Response};
use pgwire::api::store::PortalStore;
use pgwire::api::{ClientInfo, ClientPortalStore};
use pgwire::error::{PgWireError, PgWireResult};
use pgwire::messages::PgWireBackendMessage;
use std::fmt::Debug;

use crate::Connection;
use crate::valores::{error_response, to_response};

#[async_trait]
impl SimpleQueryHandler for Connection {
    async fn do_query<C>(&self, _client: &mut C, query: &str) -> PgWireResult<Vec<Response>>
    where
        C: ClientInfo + ClientPortalStore + Sink<PgWireBackendMessage> + Unpin + Send + Sync,
        C::PortalStore: PortalStore,
        C::Error: Debug,
        PgWireError: From<<C as Sink<PgWireBackendMessage>>::Error>,
    {
        // Como no Postgres, o script inteiro é lido antes; erro de sintaxe não executa nada.
        let plans = match mirage_sql::parse(query) {
            Ok(plans) => plans,
            Err(e) => return Ok(vec![error_response(&e)]),
        };
        let mut out = Vec::with_capacity(plans.len());
        for plan in plans {
            match self.run(plan) {
                Ok(result) => out.push(to_response(result, |_| FieldFormat::Text)),
                Err(e) => {
                    // Os comandos anteriores persistem; o primeiro erro encerra a lista.
                    out.push(error_response(&e));
                    break;
                }
            }
        }
        Ok(out)
    }
}
