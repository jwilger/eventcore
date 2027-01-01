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
//! cargo run --release -p eventcore-stress -- contention --concurrency 50 --duration 2m30s
//! cargo run --release -p eventcore-stress -- transfers --backend sqlite --iterations 10000
//! cargo run --release -p eventcore-stress -- projection --concurrency 20 --iterations 150
//! # Use a test database where the login can create schemas.
//! POSTGRES_DB=stress cargo run --release -p eventcore-stress -- run-all --backend postgres --duration 10s
//! cargo run -p eventcore-stress -- --help
//! ```
//!
//! | Scenario | What the tasks do | Invariant checked |
//! | --- | --- | --- |
//! | `contention` | All deposit to one shared stream, with up to 20 retries each | The stream holds exactly one event per successful command |
//! | `transfers` | Each moves one cent between two distinct accounts picked from a pool of at least two, with up to 20 retries | One credit and debit per success, and their sum is zero |
//! | `throughput` | Each deposits to a stream of its own | At least one command succeeded |
//! | `projection` | Each writes to its own stream, then one batch projection reads all pages | Every deposit succeeded, and both the applied count and each stream's balance match the writes |
//! | `pool-saturation` | Deposit through a PostgreSQL pool of 5 connections with a 5 second acquire timeout | Some command succeeded; timeouts are counted as errors |
//! | `run-all` | `contention`, `throughput`, `transfers` with 10 accounts and `projection` in turn, and `pool-saturation` on PostgreSQL | As above |
//!
//! Timed scenarios run for `--duration` (default 10 seconds, written as `30s`,
//! `2m`, `2m30s` or a bare number of seconds). `--iterations` overrides this
//! with a total number of operations across the tasks. For `projection` only,
//! `--iterations` counts deposits **per task** (default 100), without a cap
//! or floor. Projection does not accept `--duration`. `run-all` uses its
//! duration for each timed scenario and 100 deposits per task for projection.
//! Durations and counts must be positive. `--concurrency` defaults to 20
//! except for standalone `pool-saturation`, where it defaults to 100.
//!
//! # Backends
//!
//! `--backend memory` and `--backend sqlite` use a new in-memory store for
//! each scenario. `memory` is the default for every scenario except
//! `pool-saturation`, which defaults to `postgres` and skips itself on any
//! other backend. `--backend postgres` connects to the server named
//! by `POSTGRES_HOST`, `POSTGRES_PORT`, `POSTGRES_USER`, `POSTGRES_PASSWORD`
//! and `POSTGRES_DB`, which default to the server that `docker-compose up -d`
//! starts on `localhost:5433`. The connection message shows only the host,
//! port and database. Supply the password as-is, not URL-encoded.
//!
//! Each PostgreSQL scenario, including each step of `run-all`, creates a new
//! `eventcore_stress_<uuid>` schema. The login needs `CREATE` on the database.
//! Every connection uses only that schema in its search path. Projector names
//! are unique per run because advisory locks span schemas. The tool applies
//! migrations there and drops only that schema afterwards, even if migration
//! fails. If the process dies or cleanup fails, a schema can remain. Verify
//! that it belongs to a stopped run before removing it manually. Later runs
//! never reuse or remove leftover schemas.
//!
//! # Reading the report
//!
//! Latencies are per command, in microseconds, including retries and backoff.
//! `Errors` counts failed commands. `Retries` in `contention` and `transfers`
//! counts each retry hook once, including retries of failed commands. It can
//! exceed the operation count. Other scenarios do not measure retries.
//! Projection measures only catch-up. Its operation count and throughput use
//! applied events only. Failed writes, lost writers and projection failure
//! count separately as errors. Projection takes no latency samples.
//!
//! A failed invariant, a missing worker or zero successful operations prints
//! `Correctness:  FAIL` and makes the program exit with status 1. `run-all`
//! still prints the remaining reports after a check fails. Setup or cleanup
//! errors stop the run immediately. Invalid arguments exit with status 2.
//!
//! [Concurrency and retries](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/concepts/concurrency.md)
//! explains the version conflicts and retries these scenarios provoke.

mod backends;
mod config;
mod domain;
mod metrics;
mod runner;
mod scenarios;

#[cfg(test)]
#[path = "main.test.rs"]
mod tests;

use std::process::ExitCode;
use std::time::Duration;

use clap::{Args, CommandFactory, Parser, Subcommand};

use crate::config::{BackendChoice, StressConfig, parse_duration};
use crate::metrics::MetricsReport;

#[derive(Parser)]
#[command(
    name = "eventcore-stress",
    about = "Stress testing tool for EventCore backends. Failed checks exit nonzero.",
    after_help = POSTGRES_HELP
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

const POSTGRES_HELP: &str = "PostgreSQL: each scenario creates, migrates and drops its own eventcore_stress_<uuid> schema. The login needs CREATE on POSTGRES_DB. If the process dies, verify ownership before removing a leftover schema manually. Supply POSTGRES_PASSWORD without URL encoding.";

#[derive(Args)]
struct Workers {
    /// Backend to test against
    #[arg(long, default_value = "memory", value_enum)]
    backend: BackendChoice,

    /// Number of concurrent tasks
    #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u32).range(1..))]
    concurrency: u32,
}

#[derive(Args, Default)]
struct Limits {
    /// Positive test duration, e.g. 10s, 1m or 2m30s (default 10s)
    #[arg(long, value_parser = parse_duration)]
    duration: Option<Duration>,

    /// Total operations across all tasks (overrides duration)
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
    iterations: Option<u64>,
}

#[derive(Args)]
struct Timed {
    #[command(flatten)]
    workers: Workers,
    #[command(flatten)]
    limits: Limits,
}

impl Timed {
    fn config(self) -> StressConfig {
        StressConfig {
            backend: self.workers.backend,
            concurrency: self.workers.concurrency,
            duration: self.limits.duration,
            iterations: self.limits.iterations,
        }
    }
}

#[derive(Subcommand)]
enum Commands {
    /// Concurrent single-stream contention test
    #[command(after_help = POSTGRES_HELP)]
    Contention(Timed),

    /// Concurrent multi-stream transfer test
    #[command(after_help = POSTGRES_HELP)]
    Transfers {
        #[command(flatten)]
        timed: Timed,
        /// Number of accounts in the transfer pool (at least two)
        #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(u32).range(2..))]
        accounts: u32,
    },

    /// Uncontended append test (one stream per task)
    #[command(after_help = POSTGRES_HELP)]
    Throughput(Timed),

    /// Projection catch-up after concurrent writes
    #[command(after_help = POSTGRES_HELP)]
    Projection {
        #[command(flatten)]
        workers: Workers,
        /// Events to write per task
        #[arg(long, default_value_t = 100, value_parser = clap::value_parser!(u64).range(1..))]
        iterations: u64,
    },

    /// Postgres-only pool saturation test
    #[command(after_help = POSTGRES_HELP)]
    PoolSaturation {
        /// Backend to test against (anything but postgres skips the scenario)
        #[arg(long, default_value = "postgres", value_enum)]
        backend: BackendChoice,
        /// Number of concurrent tasks sharing five connections
        #[arg(long, default_value_t = 100, value_parser = clap::value_parser!(u32).range(1..))]
        concurrency: u32,
        #[command(flatten)]
        limits: Limits,
    },

    /// Run all applicable scenarios, failing if any check fails
    #[command(after_help = POSTGRES_HELP)]
    RunAll {
        #[command(flatten)]
        workers: Workers,
        /// Duration per timed scenario (default 10s, e.g. 2m30s); projection writes 100 events per task
        #[arg(long, value_parser = parse_duration)]
        duration: Option<Duration>,
    },
}

#[tokio::main]
async fn main() -> Result<ExitCode, Box<dyn std::error::Error>> {
    let cli = Cli::parse();
    let mut status = ExitCode::SUCCESS;
    let mut record = |report: MetricsReport| {
        print!("{report}");
        if report.correctness_passed == Some(false) {
            status = ExitCode::FAILURE;
        }
    };

    match cli.command {
        Commands::Contention(timed) => {
            let config = timed.config();
            backends::announce_backend(&config.backend)?;
            record(scenarios::contention::run(&config).await?);
        }
        Commands::Transfers { timed, accounts } => {
            let config = timed.config();
            backends::announce_backend(&config.backend)?;
            record(scenarios::transfers::run(&config, accounts).await?);
        }
        Commands::Throughput(timed) => {
            let config = timed.config();
            backends::announce_backend(&config.backend)?;
            record(scenarios::throughput::run(&config).await?);
        }
        Commands::Projection {
            workers,
            iterations,
        } => {
            if iterations
                .checked_mul(u64::from(workers.concurrency))
                .is_none()
            {
                Cli::command()
                    .error(
                        clap::error::ErrorKind::ValueValidation,
                        "--iterations times --concurrency exceeds the maximum event count",
                    )
                    .exit();
            }
            let config = StressConfig {
                backend: workers.backend,
                concurrency: workers.concurrency,
                duration: None,
                iterations: Some(iterations),
            };
            backends::announce_backend(&config.backend)?;
            record(scenarios::projection::run(&config).await?);
        }
        Commands::PoolSaturation {
            backend,
            concurrency,
            limits,
        } => {
            let config = StressConfig {
                backend,
                concurrency,
                duration: limits.duration,
                iterations: limits.iterations,
            };
            backends::announce_backend(&config.backend)?;
            if let Some(report) = scenarios::pool_saturation::run(&config).await? {
                record(report);
            }
        }
        Commands::RunAll { workers, duration } => {
            let config = StressConfig {
                backend: workers.backend,
                concurrency: workers.concurrency,
                duration,
                iterations: None,
            };
            backends::announce_backend(&config.backend)?;
            println!("\n--- Running all scenarios ---\n");
            record(scenarios::contention::run(&config).await?);
            record(scenarios::throughput::run(&config).await?);
            record(scenarios::transfers::run(&config, 10).await?);
            record(scenarios::projection::run(&config).await?);
            if matches!(config.backend, BackendChoice::Postgres)
                && let Some(report) = scenarios::pool_saturation::run(&config).await?
            {
                record(report);
            }
            if status == ExitCode::SUCCESS {
                println!("\n--- All scenarios complete ---");
            } else {
                eprintln!("One or more scenarios failed their correctness checks.");
            }
        }
    }
    Ok(status)
}
