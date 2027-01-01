//! Exercise the real CLI only against a disposable database, never the shared one.

use std::env;
use std::process::Command;

use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use uuid::Uuid;

#[tokio::test]
async fn scenarios_prepare_a_fresh_database_and_keep_credentials_out_of_output() {
    // Given an empty database with a dedicated login whose password isn't URL-safe
    let host = env::var("POSTGRES_HOST").unwrap_or_else(|_| "localhost".into());
    let port = env::var("POSTGRES_PORT").unwrap_or_else(|_| "5433".into());
    let options = PgConnectOptions::new()
        .host(&host)
        .port(port.parse().expect("numeric PostgreSQL port"))
        .username("postgres")
        .password("postgres")
        .database("postgres");
    let admin = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(options.clone())
        .await
        .expect("connect to test PostgreSQL");
    let name = format!("stress_{}", Uuid::now_v7().simple());
    let role = format!("login_{}", Uuid::now_v7().simple());
    let password = format!("private@/:?#%{}", Uuid::now_v7().simple());
    sqlx::query(&format!("CREATE ROLE {role} LOGIN PASSWORD '{password}'"))
        .execute(&admin)
        .await
        .expect("create disposable login");

    // When the first scenario starts from scratch and subsequent runs
    // must clean up events left behind by their predecessors
    let result = async {
        sqlx::query(&format!("CREATE DATABASE {name} OWNER {role}"))
            .execute(&admin)
            .await?;
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .connect_with(options.database(&name))
            .await?;
        let mut runs = Vec::new();
        for (scenario, expected_events) in [
            ("contention", 2),
            ("contention", 2),
            ("transfers", 4),
            ("throughput", 2),
            ("projection", 5), // Current minimum per task (#131).
            ("pool-saturation", 2),
        ] {
            let output = Command::new(env!("CARGO_BIN_EXE_eventcore-stress"))
                .args([
                    scenario,
                    "--backend",
                    "postgres",
                    "--iterations",
                    "2",
                    "--concurrency",
                    "1",
                ])
                // Never fall back to a developer's libpq defaults.
                .env("PGHOST", "/nonexistent")
                .env_remove("PGHOSTADDR")
                .env("POSTGRES_HOST", &host)
                .env("POSTGRES_PORT", &port)
                .env("POSTGRES_DB", &name)
                .env("POSTGRES_USER", &role)
                .env("POSTGRES_PASSWORD", &password)
                .output()?;
            let count = if output.status.success() {
                sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM eventcore_events")
                    .fetch_one(&pool)
                    .await?
            } else {
                0
            };
            runs.push((scenario, output, count, expected_events));
        }
        pool.close().await;
        Ok::<_, Box<dyn std::error::Error>>(runs)
    }
    .await;
    sqlx::query(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))
        .execute(&admin)
        .await
        .expect("remove disposable database");
    sqlx::query(&format!("DROP ROLE {role}"))
        .execute(&admin)
        .await
        .expect("remove disposable login");

    // Then each run succeeds in isolation, identifying only its endpoint.
    for (scenario, output, count, expected_events) in result.expect("exercise the scenarios") {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!stdout.contains("private") && !stderr.contains("private"));
        assert!(!stdout.contains(&role) && !stderr.contains(&role));
        assert!(output.status.success(), "{stderr}");
        assert!(
            stdout
                .lines()
                .any(|line| line == format!("Using PostgreSQL backend at {host}:{port}/{name}"))
        );
        assert!(stdout.contains("Correctness:  PASS"));
        assert_eq!(count, expected_events, "{scenario}");
    }
}

#[test]
fn rejected_login_does_not_echo_the_server_error() {
    // Given a login and database that do not exist on the test server
    let role = format!("missing_{}", Uuid::now_v7().simple());
    let database = format!("unused_{}", Uuid::now_v7().simple());

    // When PostgreSQL refuses the connection
    let output = Command::new(env!("CARGO_BIN_EXE_eventcore-stress"))
        .args(["contention", "--backend", "postgres"])
        .env("PGHOST", "/nonexistent")
        .env_remove("PGHOSTADDR")
        .env("POSTGRES_USER", &role)
        .env("POSTGRES_DB", database)
        .env("POSTGRES_PASSWORD", "private-test-value")
        .output()
        .unwrap();

    // Then the tool reports which step failed without quoting the login
    assert!(!output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stdout.contains(&role) && !stderr.contains(&role));
    assert!(stderr.contains("could not connect to PostgreSQL"));
}
