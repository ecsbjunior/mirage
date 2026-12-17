//! Etapa 4: startup. Um cliente `postgres` conecta no servidor em porta livre.

use std::sync::{Arc, Mutex};

use mirage_core::Database;
use postgres::NoTls;
use tokio::net::TcpListener;

/// Sobe o servidor num runtime próprio e devolve a porta escolhida.
fn start_server() -> u16 {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().expect("runtime");
        rt.block_on(async move {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
            tx.send(listener.local_addr().expect("addr").port())
                .expect("canal");
            let db = Arc::new(Mutex::new(Database::new()));
            mirage_pgwire::serve(listener, db).await.expect("serve");
        });
    });
    rx.recv().expect("porta")
}

#[test]
fn startup_connects_with_postgres_driver() {
    let port = start_server();
    let client = postgres::Client::connect(
        &format!("host=127.0.0.1 port={port} user=teste dbname=mirage"),
        NoTls,
    )
    .expect("conectar");
    // Conectar só termina depois de AuthenticationOk, ParameterStatus e ReadyForQuery.
    assert!(!client.is_closed());
}

#[test]
fn startup_accepts_simultaneous_connections() {
    let port = start_server();
    let url = format!("host=127.0.0.1 port={port} user=teste dbname=mirage");
    let a = postgres::Client::connect(&url, NoTls).expect("a");
    let b = postgres::Client::connect(&url, NoTls).expect("b");
    drop((a, b));
}
