//! Etapa 6: protocolo estendido, com o crate `postgres` (que usa binário).

use std::sync::{Arc, Mutex};

use mirage_core::Database;
use postgres::types::Type;
use postgres::{Config, NoTls};
use tokio::net::TcpListener;

/// Sobe um servidor novo num runtime próprio e devolve a porta.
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

fn connect_with(port: u16, search_path: Option<&str>) -> postgres::Client {
    let mut cfg = Config::new();
    cfg.host("127.0.0.1")
        .port(port)
        .user("teste")
        .dbname("mirage");
    if let Some(sp) = search_path {
        cfg.options(&format!("-c search_path={sp}"));
    }
    cfg.connect(NoTls).expect("conectar")
}

#[test]
fn extended_prepare_describes_params_and_columns() {
    let mut c = connect_with(start_server(), None);
    c.simple_query("CREATE TABLE t (id int4, nome text)")
        .unwrap();
    let st = c.prepare("SELECT id, nome FROM t WHERE id = $1").unwrap();
    assert_eq!(st.params(), &[Type::INT4]);
    let columns: Vec<&Type> = st.columns().iter().map(|c| c.type_()).collect();
    assert_eq!(columns, vec![&Type::INT4, &Type::TEXT]);
}

#[test]
fn extended_insert_with_params() {
    let mut c = connect_with(start_server(), None);
    c.simple_query("CREATE TABLE t (id int4, nome text)")
        .unwrap();
    let n = c
        .execute("INSERT INTO t VALUES ($1, $2)", &[&1i32, &"Ana"])
        .unwrap();
    assert_eq!(n, 1);
    let row = c
        .query_one("SELECT id, nome FROM t WHERE id = $1", &[&1i32])
        .unwrap();
    assert_eq!(row.get::<_, i32>(0), 1);
    assert_eq!(row.get::<_, &str>(1), "Ana");
}

#[test]
fn extended_bool_and_limit_with_params() {
    let mut c = connect_with(start_server(), None);
    c.simple_query("CREATE TABLE a (n int4, ativo bool)")
        .unwrap();
    c.simple_query("INSERT INTO a VALUES (1, true), (2, false), (3, true)")
        .unwrap();
    let active = c
        .query("SELECT n FROM a WHERE ativo = $1 ORDER BY n", &[&true])
        .unwrap();
    assert_eq!(active.len(), 2);
    let first = c
        .query("SELECT n FROM a ORDER BY n LIMIT $1", &[&1i64])
        .unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].get::<_, i32>(0), 1);
}

#[test]
fn extended_query_one_without_table() {
    let mut c = connect_with(start_server(), None);
    let row = c.query_one("SELECT $1", &[&"x"]).unwrap();
    assert_eq!(row.get::<_, &str>(0), "x");
}

#[test]
fn extended_error_does_not_drop_connection() {
    let mut c = connect_with(start_server(), None);
    let err = c.prepare("SELECT * FROM nao_existe").unwrap_err();
    assert_eq!(err.code().unwrap().code(), "42P01");
    // A mesma conexão responde à consulta seguinte.
    let row = c.query_one("SELECT 1", &[]).unwrap();
    assert_eq!(row.get::<_, i32>(0), 1);
}

#[test]
fn extended_search_path_isolated_per_connection() {
    let port = start_server();
    let mut admin = connect_with(port, None);
    admin
        .simple_query("CREATE SCHEMA s1; CREATE SCHEMA s2;")
        .unwrap();
    let mut a = connect_with(port, Some("s1"));
    let mut b = connect_with(port, Some("s2"));
    a.simple_query("CREATE TABLE t (x int4)").unwrap();
    b.simple_query("CREATE TABLE t (x int4)").unwrap();
    a.execute("INSERT INTO t VALUES ($1)", &[&7i32]).unwrap();
    assert_eq!(a.query("SELECT x FROM t", &[]).unwrap().len(), 1);
    assert_eq!(b.query("SELECT x FROM t", &[]).unwrap().len(), 0);
}

#[test]
fn extended_update_and_delete_return_affected_rows() {
    let port = start_server();
    let mut c = connect_with(port, None);
    c.batch_execute("CREATE TABLE ud (id int4 PRIMARY KEY, nome text)")
        .unwrap();
    c.execute("INSERT INTO ud VALUES ($1, $2)", &[&10i32, &"a"])
        .unwrap();
    c.execute("INSERT INTO ud VALUES ($1, $2)", &[&11i32, &"b"])
        .unwrap();
    let n = c
        .execute("UPDATE ud SET nome = $1 WHERE id = $2", &[&"novo", &10i32])
        .unwrap();
    assert_eq!(n, 1);
    let zero = c
        .execute("UPDATE ud SET nome = $1 WHERE id = $2", &[&"x", &99i32])
        .unwrap();
    assert_eq!(zero, 0);
    let removed_count = c
        .execute("DELETE FROM ud WHERE id = $1", &[&11i32])
        .unwrap();
    assert_eq!(removed_count, 1);
}

#[test]
fn transaction_per_connection_isolates_and_aborts() {
    let port = start_server();
    let mut a = connect_with(port, None);
    let mut b = connect_with(port, None);
    a.batch_execute("CREATE TABLE tx_proto (id int4 PRIMARY KEY)")
        .unwrap();
    a.batch_execute("BEGIN").unwrap();
    a.execute("INSERT INTO tx_proto VALUES ($1)", &[&1i32])
        .unwrap();
    // A enxerga a própria escrita; B não enxerga até o COMMIT.
    assert_eq!(a.query("SELECT id FROM tx_proto", &[]).unwrap().len(), 1);
    assert_eq!(b.query("SELECT id FROM tx_proto", &[]).unwrap().len(), 0);
    // Erro dentro da transação: a conexão A fica abortada até o fim da transação.
    assert!(
        a.execute("INSERT INTO tx_proto VALUES ($1)", &[&1i32])
            .is_err()
    );
    assert!(a.query("SELECT id FROM tx_proto", &[]).is_err());
    a.batch_execute("ROLLBACK").unwrap();
    assert_eq!(a.query("SELECT id FROM tx_proto", &[]).unwrap().len(), 0);
    a.batch_execute("BEGIN").unwrap();
    a.execute("INSERT INTO tx_proto VALUES ($1)", &[&2i32])
        .unwrap();
    a.batch_execute("COMMIT").unwrap();
    assert_eq!(b.query("SELECT id FROM tx_proto", &[]).unwrap().len(), 1);
}
