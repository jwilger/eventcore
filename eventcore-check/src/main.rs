//! The `eventcore-check` command-line program: the design check of one TEML
//! event model file. Experimental.
//!
//! The program is built only with the `experimental-teml` feature:
//!
//! ```sh
//! cargo install --path eventcore-check --features experimental-teml --locked
//! ```
//!
//! ```text
//! eventcore-check [--exact-givens] [--grouped] [--sources] [--] ROOT.teml.yaml
//! ```
//!
//! Supply one file, with flags before or after it. Use `--` before a path
//! starting with `-`. `-h`/`--help` and `-V`/`--version` print information
//! to standard output without reading a file. Unknown flags, missing files
//! on the command line and extra arguments are usage errors.
//!
//! | Flag | Effect |
//! | --- | --- |
//! | `--exact-givens` | Adds the stricter pass of `Workflow::check_exact_givens`, which can add findings. |
//! | `--grouped` | Prints each distinct message once with its number of occurrences and every location beneath it, and prints the number of distinct messages to standard output. Findings and exit code are unchanged. |
//! | `--sources` | Lists on standard output up to 500 source candidates, including declared origins and derivations. Findings and exit code are unchanged. |
//!
//! Standard output carries a first line with the model's revision and its
//! number of scenarios, and a last line with the number of findings. Findings
//! go to standard error, one per line, as a quoted location and a quoted
//! message.
//!
//! | Exit code | Meaning |
//! | --- | --- |
//! | 0 | Help or version printed, or the check has no findings. |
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

const USAGE: &str =
    "usage: eventcore-check [--exact-givens] [--grouped] [--sources] [--] ROOT.teml.yaml";
const HELP: &str = "Check a TEML model without running application code.

  --exact-givens  Match each Given exactly against a grounded Then.
  --grouped       Group identical findings and list all locations.
  --sources       Show up to 500 candidate sources for values.
  -h, --help      Show this help.
  -V, --version   Show the installed version.
  --              Treat the following argument as a path, even if it starts with '-'.

Exit status:
  0: No findings, or help or version printed.
  1: Findings to review.
  2: Wrong usage or invalid input.";

fn usage_error() -> ExitCode {
    eprintln!("{USAGE}");
    ExitCode::from(2)
}

fn main() -> ExitCode {
    let mut exact = false;
    let mut grouped = false;
    let mut sources = false;
    let mut options = true;
    let mut path = None;
    for arg in std::env::args_os().skip(1) {
        if options && arg.as_encoded_bytes().starts_with(b"-") {
            match arg.to_str() {
                Some("-h" | "--help") => {
                    println!("{USAGE}\n\n{HELP}");
                    return ExitCode::SUCCESS;
                }
                Some("-V" | "--version") => {
                    println!("eventcore-check {}", env!("CARGO_PKG_VERSION"));
                    return ExitCode::SUCCESS;
                }
                Some("--exact-givens") => exact = true,
                Some("--grouped") => grouped = true,
                Some("--sources") => sources = true,
                Some("--") => options = false,
                _ => return usage_error(),
            }
        } else if path.replace(arg).is_some() {
            return usage_error();
        }
    }
    let Some(path) = path else {
        return usage_error();
    };
    check(Path::new(&path), exact, grouped, sources)
}

fn check(path: &Path, exact: bool, grouped: bool, sources: bool) -> ExitCode {
    let model = match Workflow::load(path) {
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
