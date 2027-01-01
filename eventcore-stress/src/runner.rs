//! The task runner that every timed scenario is built on.

use std::future::Future;
use std::sync::Arc;
use std::time::Instant;

use tokio::task::JoinSet;

#[cfg(test)]
#[path = "runner.test.rs"]
mod tests;

use crate::config::StressConfig;
use crate::metrics::{MetricsReport, TaskMetrics, merge_task_metrics};

/// The outcome of one operation in a scenario: whether the command succeeded
/// and how many retries to count for it.
pub struct OperationResult {
    pub success: bool,
    pub retries: u64,
}

/// Runs `operation` repeatedly on `config.concurrency` Tokio tasks and
/// returns the merged measurements.
///
/// Each task calls `operation` with its zero-based task index in a loop and
/// records the latency of every call. With a duration, a task stops starting
/// new operations once the duration has passed, so the run lasts slightly
/// longer than asked. With iterations, the total is divided among the tasks,
/// the first tasks taking the remainder.
///
/// The CLI requires at least one worker. A missing worker result or zero
/// successful operations fails the run, even if its invariant holds.
pub async fn run_stress<F, Fut>(
    config: &StressConfig,
    scenario_name: &str,
    operation: F,
) -> MetricsReport
where
    F: Fn(u32) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = OperationResult> + Send,
{
    let concurrency = config.concurrency;
    let effective_duration = config.effective_duration();
    let effective_iterations = config.effective_iterations();

    let mut workers = JoinSet::new();
    let operation = Arc::new(operation);
    let start = Instant::now();

    // Per-task iteration count: divide total iterations evenly, give remainder
    // to the first tasks.
    let per_task_iters = effective_iterations.map(|total| {
        let base = total / concurrency as u64;
        let remainder = total % concurrency as u64;
        (base, remainder)
    });

    for task_idx in 0..concurrency {
        let op = Arc::clone(&operation);
        let task_iters = per_task_iters.map(|(base, remainder)| {
            if (task_idx as u64) < remainder {
                base + 1
            } else {
                base
            }
        });

        workers.spawn(async move {
            let mut metrics = TaskMetrics::new();
            let mut count = 0u64;

            loop {
                // Check termination condition
                if let Some(max_iters) = task_iters
                    && count >= max_iters
                {
                    break;
                }
                if let Some(dur) = effective_duration
                    && start.elapsed() >= dur
                {
                    break;
                }

                let op_start = Instant::now();
                let result = op(task_idx).await;
                let latency = op_start.elapsed();

                metrics.record(latency, result.success, result.retries);
                count += 1;
            }

            metrics
        });
    }

    let mut all_metrics = Vec::with_capacity(concurrency as usize);
    let mut failed = false;
    while let Some(result) = workers.join_next().await {
        match result {
            Ok(metrics) => all_metrics.push(metrics),
            Err(_) => {
                eprintln!(
                    "CORRECTNESS FAILURE: worker did not finish; measurements are incomplete"
                );
                failed = true;
            }
        }
    }

    let elapsed = start.elapsed();
    let merged = merge_task_metrics(all_metrics);
    if merged.successes == 0 {
        eprintln!("CORRECTNESS FAILURE: no successful operations");
        failed = true;
    }

    MetricsReport {
        scenario_name: scenario_name.to_string(),
        backend: config.backend.to_string(),
        concurrency,
        elapsed,
        metrics: merged,
        correctness_passed: Some(!failed),
    }
}

/// Runs a scenario as [`run_stress`] does, then evaluates `correctness_check`
/// and records its verdict in the report.
///
/// The check receives the number of operations that reported success.
pub async fn run_stress_with_correctness<F, Fut, C, CFut>(
    config: &StressConfig,
    scenario_name: &str,
    operation: F,
    correctness_check: C,
) -> MetricsReport
where
    F: Fn(u32) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = OperationResult> + Send,
    C: FnOnce(u64) -> CFut,
    CFut: Future<Output = bool>,
{
    let mut report = run_stress(config, scenario_name, operation).await;
    let passed = correctness_check(report.metrics.successes).await;
    if !passed {
        report.correctness_passed = Some(false);
    }
    report
}

/// Returns whether `deadline` has been reached.
pub fn is_past_deadline(deadline: Instant) -> bool {
    Instant::now() >= deadline
}
