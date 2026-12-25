//! Shared by the sql-flow integration suite and the CLI/MCP loopback test.
//! DDL belongs to this trusted fixture connection only.
use tokio_postgres::Client;
use tokio_postgres_rustls::MakeRustlsConnect;

pub async fn fixture_connection() -> Option<Client> {
    let url = match std::env::var("SQL_FLOW_TEST_POSTGRES_URL") {
        Ok(url) => url,
        Err(std::env::VarError::NotPresent) => {
            eprintln!("PostgreSQL integration skipped: set SQL_FLOW_TEST_POSTGRES_URL to an isolated test database");
            return None;
        }
        Err(_) => panic!("SQL_FLOW_TEST_POSTGRES_URL is not Unicode"),
    };
    let (client, connection) =
        tokio_postgres::connect(&url, MakeRustlsConnect::with_webpki_roots())
            .await
            .unwrap_or_else(|_| panic!("PostgreSQL test connection failed (details redacted)"));
    tokio::spawn(async move {
        let _ = connection.await;
    });
    client
        .batch_execute("SET lock_timeout = '5s'")
        .await
        .unwrap();
    Some(client)
}
