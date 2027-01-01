//! Exercise the real CLI only against a disposable database, never the shared one.

use std::env;
use std::process::{Command, Output};

use eventcore_postgres::PostgresEventStore;
use eventcore_types::ProjectorCoordinator;
use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions};
use uuid::Uuid;

async fn stress_schemas(pool: &PgPool) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT nspname::text FROM pg_namespace WHERE starts_with(nspname, 'eventcore_stress_') ORDER BY 1",
    )
    .fetch_all(pool)
    .await
}

fn check_credentials(output: &Output, role: &str) {
    for bytes in [&output.stdout, &output.stderr] {
        let text = String::from_utf8_lossy(bytes);
        assert!(!text.contains("private") && !text.contains(role));
    }
}

fn check_report(scenario: &str, output: &Output, endpoint: &str) {
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{scenario}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout.lines().any(|line| line == endpoint));
    let expected_reports = if scenario == "run-all" { 5 } else { 1 };
    assert_eq!(
        stdout.matches("Correctness:  PASS").count(),
        expected_reports,
        "{scenario}"
    );

    // Measure successful operations, not persisted rows: a transfer writes two events.
    let totals = stdout
        .lines()
        .filter_map(|line| line.strip_prefix("Total ops: "));
    let errors = stdout
        .lines()
        .filter_map(|line| line.strip_prefix("Errors: "));
    let successes: Vec<_> = totals
        .zip(errors)
        .map(|(total, errors)| {
            total.trim().parse::<u64>().expect("total operations")
                - errors.trim().parse::<u64>().expect("operation errors")
        })
        .collect();
    assert_eq!(successes.len(), expected_reports, "{scenario}");
    if scenario == "pool-saturation" {
        assert!(stdout.contains("Pool Saturation (postgres, 5 conns x 1 tasks)"));
    }
    assert_eq!(
        stdout.matches("Concurrency:  1\n").count(),
        expected_reports
    );
    match scenario {
        "run-all" => assert!(successes.iter().all(|&n| n > 0)),
        _ => assert_eq!(successes, [2], "{scenario}"),
    }
}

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
    let creation = sqlx::query(&format!("CREATE DATABASE {name} OWNER {role}"))
        .execute(&admin)
        .await;
    let drop_role = format!("DROP ROLE {role}");
    if let Err(error) = creation {
        sqlx::query(&drop_role)
            .execute(&admin)
            .await
            .expect("remove disposable login");
        panic!("could not create disposable database: {error}");
    }
    let drop_database = format!("DROP DATABASE {name} WITH (FORCE)");

    // Join before asserting the result so a failed check cannot strand the database or login.
    let result = tokio::spawn(async move {
        let endpoint = format!("Using PostgreSQL backend at {host}:{port}/{name}");
        let run = |scenario: &str| {
            let mut command = Command::new(env!("CARGO_BIN_EXE_eventcore-stress"));
            command.args([scenario, "--backend", "postgres", "--concurrency", "1"]);
            if scenario == "run-all" {
                command.args(["--duration", "1s"]);
            } else {
                command.args(["--iterations", "2"]);
            }
            let output = command
                // Never fall back to a developer's libpq defaults.
                .env("PGHOST", "/nonexistent")
                .env_remove("PGHOSTADDR")
                .env("PGOPTIONS", "-c search_path=public")
                .env("POSTGRES_HOST", &host)
                .env("POSTGRES_PORT", &port)
                .env("POSTGRES_DB", &name)
                .env("POSTGRES_USER", &role)
                .env("POSTGRES_PASSWORD", &password)
                .output().expect("run stress CLI");
            check_credentials(&output, &role);
            output
        };
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .connect_with(options.clone().database(&name).username(&role).password(&password))
            .await?;

        // When starting from scratch, no EventCore tables should appear in public.
        check_report("contention", &run("contention"), &endpoint);
        assert!(sqlx::query_scalar::<_, bool>("SELECT to_regclass('public.eventcore_events') IS NULL")
            .fetch_one(&pool).await?);
        assert!(stress_schemas(&pool).await?.is_empty());

        // Give the CLI full ownership of a real public log and a lookalike schema.
        // Neither permissions nor a guard against truncation should be needed for isolation.
        let existing = format!("eventcore_stress_{}", Uuid::new_v4().simple());
        PostgresEventStore::from_pool(pool.clone()).try_migrate().await?;
        sqlx::query(&format!("CREATE SCHEMA {existing}")).execute(&pool).await?;
        sqlx::raw_sql(
            "INSERT INTO public.eventcore_events (event_id, stream_id, event_type, event_data)
             VALUES (gen_random_uuid(), 'keep', 'Sentinel', '{}');
             INSERT INTO public.eventcore_subscription_versions (subscription_name, last_position)
             SELECT 'balance-tracker', event_id FROM public.eventcore_events;
             CREATE TABLE public.migration_paths (path text PRIMARY KEY);",
        ).execute(&pool).await?;

        // Observe the actual search path during migrations in this disposable database only.
        let db_admin = PgPoolOptions::new().max_connections(1)
            .connect_with(options.database(&name)).await?;
        sqlx::raw_sql(
            "CREATE FUNCTION public.observe_migration() RETURNS event_trigger LANGUAGE plpgsql AS $$
             BEGIN INSERT INTO public.migration_paths VALUES (current_setting('search_path'))
                   ON CONFLICT DO NOTHING; END $$;
             CREATE EVENT TRIGGER observe_migration ON ddl_command_start WHEN TAG IN ('CREATE TABLE')
             EXECUTE FUNCTION public.observe_migration();",
        ).execute(&db_admin).await?;

        // Advisory locks are database-wide, even across separate schemas.
        let guard = PostgresEventStore::from_pool(db_admin.clone()).try_acquire("balance-tracker").await?;
        // When repeating the first scenario, running the others and running them together
        for scenario in ["contention", "transfers", "throughput", "projection", "pool-saturation", "run-all"] {
            let output = run(scenario);
            // Then the log, checkpoint and pre-existing schema survive every invocation.
            let intact = sqlx::query_scalar::<_, bool>(
                "SELECT (SELECT count(*) FROM public.eventcore_events) = 1 AND EXISTS (
                     SELECT FROM public.eventcore_events e JOIN public.eventcore_subscription_versions s
                     ON e.event_id = s.last_position WHERE e.stream_id = 'keep' AND s.subscription_name = 'balance-tracker')",
            ).fetch_one(&pool).await?;
            assert!(intact, "{scenario} changed the public log or checkpoint");
            assert_eq!(stress_schemas(&pool).await?, [existing.as_str()], "{scenario}");
            check_report(scenario, &output, &endpoint);
        }
        guard.release().await?;
        let paths: Vec<String> = sqlx::query_scalar("SELECT path FROM public.migration_paths")
            .fetch_all(&pool).await?;
        assert_eq!(paths.len(), 10, "five individual scenarios and five in run-all");
        for path in paths {
            let id = path.strip_prefix("eventcore_stress_").expect("only the stress schema");
            Uuid::parse_str(id).expect("a fresh UUID without a public fallback");
        }

        // Make only transfers fail in each fresh schema, without failing setup.
        // A later passing report must not hide an earlier failure in run-all.
        sqlx::raw_sql(
            "CREATE FUNCTION public.reject_transfers() RETURNS event_trigger LANGUAGE plpgsql AS $$
             BEGIN
               IF to_regclass('eventcore_events') IS NOT NULL AND NOT EXISTS (
                   SELECT FROM pg_constraint WHERE conname = 'reject_transfer'
                     AND conrelid = to_regclass('eventcore_events')) THEN
                 ALTER TABLE eventcore_events ADD CONSTRAINT reject_transfer CHECK (event_type <> 'TransferEvent');
               END IF;
             END $$;
             CREATE EVENT TRIGGER reject_transfers ON ddl_command_end WHEN TAG IN ('CREATE TABLE')
             EXECUTE FUNCTION public.reject_transfers();",
        ).execute(&db_admin).await?;
        for scenario in ["transfers", "run-all"] {
            let failed = run(scenario);
            let stdout = String::from_utf8_lossy(&failed.stdout);
            assert_eq!(failed.status.code(), Some(1), "{stdout}");
            assert_eq!(stdout.matches("Correctness:  FAIL").count(), 1, "{stdout}");
            if scenario == "run-all" {
                assert_eq!(stdout.matches("Correctness:  PASS").count(), 4, "{stdout}");
                assert!(stdout.contains("Pool Saturation"));
                assert!(!stdout.contains("All scenarios complete"));
            }
            assert_eq!(stress_schemas(&pool).await?, [existing.as_str()]);
        }

        // Fail migration after schema creation, with a server error that quotes the login.
        sqlx::raw_sql(
            "CREATE OR REPLACE FUNCTION public.observe_migration() RETURNS event_trigger LANGUAGE plpgsql AS $$
             BEGIN RAISE EXCEPTION 'private failure for %', current_user; END $$;",
        ).execute(&db_admin).await?;
        let failed = run("contention");
        assert!(!failed.status.success());
        assert!(String::from_utf8_lossy(&failed.stderr).contains("migrat"));
        assert_eq!(stress_schemas(&pool).await?, [existing]);
        db_admin.close().await;
        pool.close().await;
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
    }).await;
    sqlx::query(&drop_database)
        .execute(&admin)
        .await
        .expect("remove disposable database");
    sqlx::query(&drop_role)
        .execute(&admin)
        .await
        .expect("remove disposable login");
    result
        .expect("scenario assertions")
        .expect("exercise the scenarios");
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
    check_credentials(&output, &role);
    assert!(String::from_utf8_lossy(&output.stderr).contains("could not connect to PostgreSQL"));
}
