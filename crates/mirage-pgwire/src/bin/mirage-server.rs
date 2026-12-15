//! Sobe o mirage como servidor com o protocolo do PostgreSQL.
//!
//! Uso: mirage-server [--host 127.0.0.1] [--port 5432]   (porta 0 escolhe uma livre)

use std::sync::{Arc, Mutex};

use mirage_core::Database;
use tokio::net::TcpListener;

fn parse_args(args: &[String]) -> Result<(String, u16), String> {
    let mut host = "127.0.0.1".to_owned();
    let mut port: u16 = 5432;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--host" => host = it.next().ok_or("--host sem valor")?.clone(),
            "--port" => {
                port = it
                    .next()
                    .ok_or("--port sem valor")?
                    .parse()
                    .map_err(|_| "--port inválida".to_owned())?
            }
            other => return Err(format!("argumento desconhecido: {other}")),
        }
    }
    Ok((host, port))
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (host, port) = match parse_args(&args) {
        Ok(v) => v,
        Err(msg) => {
            eprintln!("{msg}\nuso: mirage-server [--host 127.0.0.1] [--port 5432]");
            std::process::exit(2);
        }
    };
    let listener = TcpListener::bind((host.as_str(), port)).await?;
    println!("mirage escutando em {}", listener.local_addr()?);
    mirage_pgwire::serve(listener, Arc::new(Mutex::new(Database::new()))).await
}
