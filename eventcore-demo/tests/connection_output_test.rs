//! Exercise the demo's public output without requiring a PostgreSQL server.

use std::net::TcpListener;
use std::process::Command;

#[test]
fn demo_reports_only_the_postgres_endpoint_even_when_connection_fails() {
    // Given a local endpoint that disconnects immediately, and credentials
    // in both places supported by PostgreSQL URLs.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || drop(listener.accept()));
    let url = format!(
        "postgres://alice:private%40value@{address}/bank?password=private-query&sslmode=disable"
    );

    // When the binary attempts to connect
    let output = Command::new(env!("CARGO_BIN_EXE_eventcore-demo"))
        .env("DATABASE_URL", url)
        .output()
        .unwrap();

    // Then both output streams omit the credentials, but the target is clear.
    assert!(!output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stdout.contains("private") && !stderr.contains("private"));
    assert!(
        stdout
            .lines()
            .any(|line| line == format!("Connecting to Postgres at {address}/bank"))
    );
    assert!(stderr.contains("demo failed: could not connect to PostgreSQL"));
}

#[test]
fn malformed_database_url_is_not_echoed_in_an_error() {
    // Given malformed URLs, including ones SQLx would interpret as database paths
    for url in [
        "postgres://alice:private-value@localhost:not-a-port/bank",
        "postgres:alice:private-value@localhost/bank",
        "postgres:///alice:private-value@localhost/bank",
    ] {
        // When the demo reports the error
        let output = Command::new(env!("CARGO_BIN_EXE_eventcore-demo"))
            .env("DATABASE_URL", url)
            .env("PGHOST", "/nonexistent")
            .output()
            .unwrap();

        // Then no unparsed input reaches either stream.
        assert!(!output.status.success());
        assert!(!String::from_utf8_lossy(&output.stdout).contains("private"));
        assert_eq!(
            String::from_utf8_lossy(&output.stderr).trim(),
            "demo failed: invalid PostgreSQL DATABASE_URL"
        );
    }
}
