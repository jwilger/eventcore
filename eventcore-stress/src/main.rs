//! A load-testing program for EventCore's event store backends.
//!
//! `eventcore-stress` runs many commands concurrently through
//! `eventcore::execute` against the in-memory, SQLite or PostgreSQL backend,
//! reports throughput, latency percentiles, errors and retries, and checks an
//! invariant afterwards. Use it to compare backends under contention, to look
//! for lost or duplicated writes after a change to a backend, and to see how
//! retries grow with the number of writers. It is not published, and it is a
//! binary only.
//!
//! # Run it
//!
//! From the repository root:
//!
//! ```sh
//! cargo run --release -p eventcore-stress -- contention --concurrency 50 --duration 30s
//! cargo run --release -p eventcore-stress -- transfers --backend sqlite --iterations 10000
//! cargo run --release -p eventcore-stress -- run-all --backend postgres --duration 10s
//! cargo run -p eventcore-stress -- --help
//! ```
//!
//! | Scenario | What the tasks do | Invariant checked |
//! | --- | --- | --- |
//! | `contention` | All deposit to one shared stream, with up to 20 retries each | The stream holds exactly one event per successful command |
//! | `transfers` | Each moves one cent between two accounts picked at random from a pool, writing to both streams, with up to 20 retries | Credits and debits across all accounts sum to zero |
//! | `throughput` | Each deposits to a stream of its own | At least one command succeeded |
//! | `projection` | Each writes to a stream of its own, and then one batch-mode projection reads everything | The read model has a non-zero balance for every stream |
//! | `pool-saturation` | 100 tasks deposit through a PostgreSQL pool of 5 connections with a 5 second acquire timeout | None: errors are expected and counted, and the report always shows `Correctness: PASS` |
//! | `run-all` | `contention`, `throughput`, `transfers` with 10 accounts and `projection` in turn, and `pool-saturation` on PostgreSQL | As above |
//!
//! A scenario runs for `--duration` (default 10 seconds, written as `30s`,
//! `2m` or a bare number of seconds) or, if `--iterations` is given, until
//! that many operations in total have been made across all tasks.
//!
//! The `projection` scenario differs. It accepts `--duration` and ignores
//! it, and its `--iterations` counts events per task, not in total. That
//! count is capped at 900 divided by the number of tasks and then raised to
//! at least 5, without a message when the value given is changed
//! ([#131](https://github.com/jwilger/eventcore/issues/131)). The cap is meant to
//! keep the total below the 1,000 events one batch-mode projection run
//! delivers ([#56](https://github.com/jwilger/eventcore/issues/56)), and up
//! to 180 tasks it does. The floor of 5 overrides it beyond that: above 200
//! tasks the scenario writes more than 1,000 events, and it then either
//! reports `PASS` for a projection that read only part of them or reports
//! `FAIL` ([#133](https://github.com/jwilger/eventcore/issues/133)).
//!
//! `pool-saturation` always runs 100 tasks, whatever `--concurrency` says
//! ([#131](https://github.com/jwilger/eventcore/issues/131)). The other
//! scenarios do not validate their numbers: `--concurrency 0` makes the task
//! runner panic, `transfers --accounts 1` never finishes, and
//! `transfers --accounts 0` panics in every task and then reports
//! `Correctness: PASS` over zero operations
//! ([#126](https://github.com/jwilger/eventcore/issues/126)).
//!
//! # Backends
//!
//! `--backend memory` and `--backend sqlite` use a new in-memory store for
//! each scenario. `memory` is the default for every scenario except
//! `pool-saturation`, which defaults to `postgres` and skips itself on any
//! other backend. `--backend postgres` connects to the server named
//! by `POSTGRES_HOST`, `POSTGRES_PORT`, `POSTGRES_USER`, `POSTGRES_PASSWORD`
//! and `POSTGRES_DB`, which default to the server that `docker-compose up -d`
//! starts on `localhost:5433`. The program prints the connection string it
//! builds, password included
//! ([#130](https://github.com/jwilger/eventcore/issues/130)).
//!
//! With the PostgreSQL backend the program first truncates
//! `eventcore_events` and `eventcore_subscription_versions`, deleting every
//! event and checkpoint in that database. Point it only at a database whose
//! contents you can lose. The truncation runs before the scenario applies
//! EventCore's migrations, so on a database that has never been migrated the
//! program stops with a "relation does not exist" error
//! ([#128](https://github.com/jwilger/eventcore/issues/128)); migrate the database
//! once beforehand.
//!
//! # Reading the report
//!
//! Latencies are per command, in microseconds, measured around `execute` and
//! so including retries and their backoff. `Errors` counts commands that
//! failed, which under contention means their retries ran out. `Retries` in
//! `contention` and `transfers` adds up, for every command, the retries that
//! any task made while that command was running, so with more than one task
//! it overstates the true number several times over
//! ([#127](https://github.com/jwilger/eventcore/issues/127)). The other scenarios
//! always report zero retries.
//!
//! `Correctness` is the scenario's invariant. When it does not hold, the
//! report on standard output shows `FAIL` and the reason goes to standard
//! error. The program still exits with status 0
//! ([#129](https://github.com/jwilger/eventcore/issues/129)), so a script has to
//! read the report to detect a failure.
//!
//! [Concurrency and retries](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/concepts/concurrency.md)
//! explains the version conflicts and retries these scenarios provoke.

mod backends;
mod config;
mod domain;
mod metrics;
mod runner;
mod scenarios;

use clap::{Parser, Subcommand};

use crate::config::{BackendChoice, StressConfig, parse_duration};

#[derive(Parser)]
#[command(
    name = "eventcore-stress",
    about = "Stress testing tool for EventCore backends"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Concurrent single-stream contention test
    Contention {
        /// Backend to test against
        #[arg(long, default_value = "memory", value_enum)]
        backend: BackendChoice,

        /// Number of concurrent tasks
        #[arg(long, default_value_t = 20)]
        concurrency: u32,

        /// Test duration, e.g. "10s" or "1m" (default 10s)
        #[arg(long, value_parser = parse_duration)]
        duration: Option<std::time::Duration>,

        /// Total operations across all tasks (overrides duration)
        #[arg(long)]
        iterations: Option<u64>,
    },

    /// Concurrent multi-stream transfer test
    Transfers {
        /// Backend to test against
        #[arg(long, default_value = "memory", value_enum)]
        backend: BackendChoice,

        /// Number of concurrent tasks
        #[arg(long, default_value_t = 20)]
        concurrency: u32,

        /// Test duration, e.g. "10s" or "1m" (default 10s)
        #[arg(long, value_parser = parse_duration)]
        duration: Option<std::time::Duration>,

        /// Total operations across all tasks (overrides duration)
        #[arg(long)]
        iterations: Option<u64>,

        /// Number of accounts in the transfer pool
        #[arg(long, default_value_t = 10)]
        accounts: u32,
    },

    /// Uncontended append test (one stream per task)
    Throughput {
        /// Backend to test against
        #[arg(long, default_value = "memory", value_enum)]
        backend: BackendChoice,

        /// Number of concurrent tasks
        #[arg(long, default_value_t = 20)]
        concurrency: u32,

        /// Test duration, e.g. "10s" or "1m" (default 10s)
        #[arg(long, value_parser = parse_duration)]
        duration: Option<std::time::Duration>,

        /// Total operations across all tasks (overrides duration)
        #[arg(long)]
        iterations: Option<u64>,
    },

    /// Projection catch-up after concurrent writes
    Projection {
        /// Backend to test against
        #[arg(long, default_value = "memory", value_enum)]
        backend: BackendChoice,

        /// Number of concurrent writer tasks
        #[arg(long, default_value_t = 20)]
        concurrency: u32,

        /// Events to write per task (at most 900 / concurrency, at least 5)
        #[arg(long)]
        iterations: Option<u64>,

        /// Ignored by this scenario
        #[arg(long, value_parser = parse_duration)]
        duration: Option<std::time::Duration>,
    },

    /// Postgres-only pool saturation test
    PoolSaturation {
        /// Backend to test against (anything but postgres skips the scenario)
        #[arg(long, default_value = "postgres", value_enum)]
        backend: BackendChoice,

        /// Ignored: this scenario always runs 100 tasks
        #[arg(long, default_value_t = 100)]
        concurrency: u32,

        /// Test duration, e.g. "10s" or "1m" (default 10s)
        #[arg(long, value_parser = parse_duration)]
        duration: Option<std::time::Duration>,

        /// Total operations across all tasks (overrides duration)
        #[arg(long)]
        iterations: Option<u64>,
    },

    /// Run all applicable scenarios
    RunAll {
        /// Backend to test against
        #[arg(long, default_value = "memory", value_enum)]
        backend: BackendChoice,

        /// Number of concurrent tasks
        #[arg(long, default_value_t = 20)]
        concurrency: u32,

        /// Test duration per scenario, e.g. "10s" or "1m" (default 10s)
        #[arg(long, value_parser = parse_duration)]
        duration: Option<std::time::Duration>,
    },
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();

    match cli.command {
        Commands::Contention {
            backend,
            concurrency,
            duration,
            iterations,
        } => {
            let config = StressConfig {
                backend: backend.clone(),
                concurrency,
                duration,
                iterations,
            };
            backends::print_backend_info(&backend);
            if matches!(backend, BackendChoice::Postgres) {
                backends::clean_postgres_database().await?;
            }
            let report = scenarios::contention::run(&config).await;
            print!("{report}");
        }

        Commands::Transfers {
            backend,
            concurrency,
            duration,
            iterations,
            accounts,
        } => {
            let config = StressConfig {
                backend: backend.clone(),
                concurrency,
                duration,
                iterations,
            };
            backends::print_backend_info(&backend);
            if matches!(backend, BackendChoice::Postgres) {
                backends::clean_postgres_database().await?;
            }
            let report = scenarios::transfers::run(&config, accounts).await;
            print!("{report}");
        }

        Commands::Throughput {
            backend,
            concurrency,
            duration,
            iterations,
        } => {
            let config = StressConfig {
                backend: backend.clone(),
                concurrency,
                duration,
                iterations,
            };
            backends::print_backend_info(&backend);
            if matches!(backend, BackendChoice::Postgres) {
                backends::clean_postgres_database().await?;
            }
            let report = scenarios::throughput::run(&config).await;
            print!("{report}");
        }

        Commands::Projection {
            backend,
            concurrency,
            iterations,
            duration,
        } => {
            let config = StressConfig {
                backend: backend.clone(),
                concurrency,
                duration,
                iterations,
            };
            backends::print_backend_info(&backend);
            if matches!(backend, BackendChoice::Postgres) {
                backends::clean_postgres_database().await?;
            }
            let report = scenarios::projection::run(&config).await;
            print!("{report}");
        }

        Commands::PoolSaturation {
            backend,
            concurrency,
            duration,
            iterations,
        } => {
            let config = StressConfig {
                backend: backend.clone(),
                concurrency,
                duration,
                iterations,
            };
            backends::print_backend_info(&backend);
            if matches!(backend, BackendChoice::Postgres) {
                backends::clean_postgres_database().await?;
            }
            if let Some(report) = scenarios::pool_saturation::run(&config).await {
                print!("{report}");
            }
        }

        Commands::RunAll {
            backend,
            concurrency,
            duration,
        } => {
            let config = StressConfig {
                backend: backend.clone(),
                concurrency,
                duration,
                iterations: None,
            };
            backends::print_backend_info(&backend);

            if matches!(backend, BackendChoice::Postgres) {
                backends::clean_postgres_database().await?;
            }

            println!("\n--- Running all scenarios ---\n");

            let report = scenarios::contention::run(&config).await;
            print!("{report}");

            let report = scenarios::throughput::run(&config).await;
            print!("{report}");

            let report = scenarios::transfers::run(&config, 10).await;
            print!("{report}");

            // Projection needs a clean store to validate correctness
            // (previous scenarios pollute the database with unrelated events)
            if matches!(backend, BackendChoice::Postgres) {
                backends::clean_postgres_database().await?;
            }
            let proj_config = StressConfig {
                iterations: Some(100),
                ..config.clone()
            };
            let report = scenarios::projection::run(&proj_config).await;
            print!("{report}");

            if matches!(backend, BackendChoice::Postgres)
                && let Some(report) = scenarios::pool_saturation::run(&config).await
            {
                print!("{report}");
            }

            println!("\n--- All scenarios complete ---");
        }
    }

    Ok(())
}
