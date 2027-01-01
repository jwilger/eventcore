//! The `eventcore-check` command-line program: the design check of one TEML
//! event model file. Experimental.
//!
//! The program is built only with the `experimental-teml` feature:
//!
//! ```sh
//! cargo install eventcore-check --version 3.1.0 --features experimental-teml --locked
//! ```
//!
//! ```text
//! eventcore-check [--exact-givens] [--grouped] [--sources] ROOT.teml.yaml
//! ```
//!
//! It takes exactly one file, and the flags must come before it. Run with no
//! arguments, or with anything after the file name, it prints the usage line
//! to standard error and exits with 2. There is no `--help` or `--version`:
//! either is taken as the file name and reported as unreadable input
//! ([#97](https://github.com/jwilger/eventcore/issues/97)).
//!
//! | Flag | Effect |
//! | --- | --- |
//! | `--exact-givens` | Adds the stricter pass of `Workflow::check_exact_givens`, which can add findings. |
//! | `--grouped` | Prints each distinct message once with its number of occurrences and every location beneath it, and prints the number of distinct messages to standard output. Findings and exit code are unchanged. |
//! | `--sources` | Lists on standard output the direct sources the check found, up to 500. Findings and exit code are unchanged. |
//!
//! Standard output carries a first line with the model's revision and its
//! number of scenarios, and a last line with the number of findings. Findings
//! go to standard error, one per line, as a quoted location and a quoted
//! message.
//!
//! | Exit code | Meaning |
//! | --- | --- |
//! | 0 | The file loaded and the check has no findings. |
//! | 1 | The file loaded and there is at least one finding to review. |
//! | 2 | Wrong usage, or the file could not be read or was rejected. |
//!
//! The program runs the design check only. Comparing a model with code and
//! running its scenarios need the library and bound Rust types; see the
//! `eventcore_check` crate documentation and
//! [Checking scenarios with eventcore-check](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/experimental/eventcore-check.md).

use std::collections::BTreeMap;
use std::path::Path;
use std::process::ExitCode;

use eventcore_check::teml::{DesignReport, Workflow};

fn print_sources(report: &DesignReport) {
    println!(
        "Source candidates (up to 500): local support only, not proof of actual use, identity or business rules"
    );
    for source in &report.sources {
        println!("source: {:?}: {:?}", source.at, source.message);
    }
    if report.sources_truncated {
        println!("Source candidates truncated: true");
    }
}

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let mut exact = false;
    let mut grouped = false;
    let mut sources = false;
    let path = loop {
        match args.next() {
            Some(arg) if arg == "--exact-givens" => exact = true,
            Some(arg) if arg == "--grouped" => grouped = true,
            Some(arg) if arg == "--sources" => sources = true,
            other => break other,
        }
    };
    let (Some(path), None) = (path, args.next()) else {
        eprintln!("usage: eventcore-check [--exact-givens] [--grouped] [--sources] ROOT.teml.yaml");
        return ExitCode::from(2);
    };
    let model = match Workflow::load(Path::new(&path)) {
        Ok(model) => model,
        Err(message) => {
            eprintln!("invalid or unsupported input: {message:?}");
            return ExitCode::from(2);
        }
    };
    println!(
        "revision {} ({} scenarios)",
        model.revision(),
        model.scenario_count()
    );
    let report = model.design_report(exact);
    if sources {
        print_sources(&report);
    }
    let findings = report.findings;
    if grouped {
        // Group only identical text. Locations are untrusted display labels,
        // not identifiers: never split them or discard repeated occurrences.
        let mut questions = BTreeMap::<_, Vec<_>>::new();
        for issue in &findings {
            questions.entry(&issue.message).or_default().push(&issue.at);
        }
        println!("{} distinct messages", questions.len());
        for (message, locations) in questions {
            eprintln!("{message:?} ({} occurrences)", locations.len());
            for location in locations {
                eprintln!("  {location:?}");
            }
        }
    } else {
        for issue in &findings {
            eprintln!("{:?}: {:?}", issue.at, issue.message);
        }
    }
    println!(
        "{} findings in structural scenario checks; subject identity, joint reachability, undocumented inputs and business rules are not proved",
        findings.len()
    );
    if findings.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
