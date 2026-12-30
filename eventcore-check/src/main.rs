use std::path::Path;
use std::process::ExitCode;

use eventcore_check::teml::Workflow;

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1).peekable();
    let exact = args.next_if(|arg| arg == "--exact-givens").is_some();
    let (Some(path), None) = (args.next(), args.next()) else {
        eprintln!("usage: eventcore-check [--exact-givens] ROOT.teml.yaml");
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
    let findings = if exact {
        model.check_exact_givens()
    } else {
        model.check()
    };
    for issue in &findings {
        eprintln!("{:?}: {:?}", issue.at, issue.message);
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
