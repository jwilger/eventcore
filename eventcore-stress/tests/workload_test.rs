use std::process::Command;

#[test]
fn projection_reports_the_exact_requested_workload_across_pages() {
    // Given one small run and two multi-page runs, including more than 200 tasks
    for (backend, tasks, per_task) in [("memory", 2, 1), ("memory", 201, 6), ("sqlite", 2, 501)] {
        // When the CLI catches up the full projection
        let output = Command::new(env!("CARGO_BIN_EXE_eventcore-stress"))
            .args([
                "projection",
                "--backend",
                backend,
                "--concurrency",
                &tasks.to_string(),
                "--iterations",
                &per_task.to_string(),
            ])
            .output()
            .unwrap();
        // Then the write count, applied count and report agree without a cap or floor
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!String::from_utf8_lossy(&output.stderr).contains("CORRECTNESS FAILURE"));
        let text = String::from_utf8(output.stdout).unwrap();
        let expected = tasks * per_task;
        assert!(
            text.contains(&format!("{expected} events written across {tasks} streams")),
            "{text}"
        );
        assert!(
            text.contains(&format!("projected {expected} events in")),
            "{text}"
        );
        assert!(
            text.contains(&format!("Total ops:    {expected}\n")),
            "{text}"
        );
        assert!(text.contains("Correctness:  PASS"));
    }
}

#[test]
fn projection_rejects_ignored_duration_and_unrepresentable_event_totals() {
    // Given settings that would be ignored or overflow the totals
    for (option, value) in [
        ("--duration", "1s"),
        ("--iterations", "18446744073709551615"),
    ] {
        // When parsing them, before opening a store
        let output = Command::new(env!("CARGO_BIN_EXE_eventcore-stress"))
            .env("POSTGRES_PORT", "invalid")
            .args([
                "projection",
                "--backend",
                "postgres",
                "--concurrency",
                "2",
                option,
                value,
            ])
            .output()
            .unwrap();
        // Then the CLI identifies the bad option with a usage error
        assert_eq!(output.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&output.stderr).contains(option));
        assert!(output.stdout.is_empty());
    }
}
