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
