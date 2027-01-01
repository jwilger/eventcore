//! Command-line configuration shared by every scenario.

use std::fmt;
use std::time::Duration;

/// The event store backend a scenario runs against.
#[derive(Debug, Clone, clap::ValueEnum)]
pub enum BackendChoice {
    Memory,
    Sqlite,
    Postgres,
}

impl fmt::Display for BackendChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BackendChoice::Memory => write!(f, "memory"),
            BackendChoice::Sqlite => write!(f, "sqlite"),
            BackendChoice::Postgres => write!(f, "postgres"),
        }
    }
}

/// The settings every scenario takes: backend, number of tasks, and when to
/// stop.
#[derive(Debug, Clone)]
pub struct StressConfig {
    pub backend: BackendChoice,
    pub concurrency: u32,
    pub duration: Option<Duration>,
    pub iterations: Option<u64>,
}

impl StressConfig {
    /// Returns how long the scenario should run, or `None` if it stops after
    /// a number of iterations instead.
    ///
    /// Iterations take precedence. With neither set, the duration is 10
    /// seconds.
    pub fn effective_duration(&self) -> Option<Duration> {
        if self.iterations.is_some() {
            None
        } else {
            Some(self.duration.unwrap_or(Duration::from_secs(10)))
        }
    }

    /// Returns the total number of operations to make across all tasks, if
    /// a timed scenario is bounded by iterations. For projection this count
    /// is per writer instead.
    pub fn effective_iterations(&self) -> Option<u64> {
        self.iterations
    }
}

/// Parses a duration given on the command line.
///
/// Accepts whole seconds with an `s` suffix (`30s`), whole minutes with an
/// `m` suffix (`2m`), a bare number of seconds (`30`) or both units in
/// order (`2m30s`). The total must fit in a positive `u64` count of seconds.
pub fn parse_duration(s: &str) -> Result<Duration, String> {
    fn number(input: &str) -> Result<u64, String> {
        input
            .trim()
            .parse()
            .map_err(|_| "expected whole minutes or seconds, e.g. 2m30s".into())
    }

    let input = s.trim();
    let total = if let Some((minutes, rest)) = input.split_once('m') {
        let seconds = if rest.is_empty() {
            0
        } else {
            number(
                rest.strip_suffix('s')
                    .ok_or("expected seconds after minutes, e.g. 2m30s")?,
            )?
        };
        number(minutes)?
            .checked_mul(60)
            .and_then(|n| n.checked_add(seconds))
            .ok_or("duration exceeds the maximum number of seconds")?
    } else {
        number(input.strip_suffix('s').unwrap_or(input))?
    };
    if total == 0 {
        return Err("duration must be positive".into());
    }
    Ok(Duration::from_secs(total))
}
