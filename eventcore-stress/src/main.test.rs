use std::time::Duration;

use clap::Parser;

use super::{Cli, parse_duration};

#[test]
fn rejects_invalid_workloads_before_contacting_any_backend() {
    for scenario in [
        "contention",
        "throughput",
        "transfers",
        "projection",
        "pool-saturation",
        "run-all",
    ] {
        let rejects = |option: &str, value: &str| {
            let error = Cli::try_parse_from(["stress", scenario, option, value])
                .err()
                .unwrap_or_else(|| panic!("accepted {scenario} {option} {value}"));
            assert_eq!(error.exit_code(), 2);
            assert!(error.to_string().contains(option));
        };
        rejects("--concurrency", "0");
        if scenario != "run-all" {
            rejects("--iterations", "0");
        }
        if scenario != "projection" {
            rejects("--duration", "0s");
        }
        if scenario == "transfers" {
            rejects("--accounts", "0");
            rejects("--accounts", "1");
            assert!(Cli::try_parse_from(["stress", scenario, "--accounts", "2"]).is_ok());
        }
    }
}

#[test]
fn durations_accept_whole_minutes_and_seconds_up_to_the_maximum() {
    for (value, seconds) in [
        ("30", 30),
        ("30s", 30),
        ("2m", 120),
        ("2m30s", 150),
        ("0m1s", 1),
        ("307445734561825860m15s", u64::MAX),
    ] {
        assert_eq!(
            parse_duration(value),
            Ok(Duration::from_secs(seconds)),
            "{value}"
        );
    }
}

#[test]
fn duration_errors_do_not_wrap_or_panic() {
    for value in [
        "307445734561825861m",
        "307445734561825860m16s",
        "18446744073709551616",
        "",
        "1m1",
        "1s1m",
        "2mm",
        "1ms",
        "1m0.5s",
        "-1s",
        "0m0s",
    ] {
        assert!(parse_duration(value).is_err(), "accepted {value}");
    }
}
