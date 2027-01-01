#![cfg(feature = "experimental-teml")]

use std::fs::{self, File};
use std::io::Write;
use std::process::{Command, Output};

const MODEL: &str = r#"apiVersion: teml.org/v-beta-001
systems: [Board]
views: [{Card: {title: s}}]
slices:
  - Save:
      trigger: {system: Board}
      command: {Save: {title: s}}
      events: [{Saved: {title: s}}]
      views: [{Card: [title]}]
      specs:
        - name: 'save "card"'
          given: []
          when: {Save: {title: private-title}}
          then: [{Saved: {title: private-title}}]
  - Show:
      view: Card
      specs:
        - name: empty
          given: []
          then: [{Card: {title: blank}}]
        - name: saved
          given: [{Saved: {title: private-title}}]
          then: [{Card: {title: private-title}}]
"#;

fn run(model: &str, flags: &[&str]) -> Output {
    let path = std::env::temp_dir().join(format!(
        "ec-sources-{}-{:?}.yaml",
        std::process::id(),
        std::thread::current().id()
    ));
    File::create_new(&path)
        .unwrap()
        .write_all(model.as_bytes())
        .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_eventcore-check"))
        .args(flags)
        .arg(&path)
        .output();
    fs::remove_file(path).unwrap();
    output.unwrap()
}

fn cli(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_eventcore-check"))
        .args(args)
        .output()
        .expect("run eventcore-check")
}

#[test]
fn help_and_version_need_no_input() {
    // Given no model, when requesting information, then print it only on stdout.
    for flag in ["-h", "--help"] {
        let output = cli(&[flag]);
        assert!(output.status.success(), "{output:?}");
        assert!(output.stderr.is_empty());
        let help = String::from_utf8(output.stdout).unwrap();
        for phrase in [
            "usage:",
            "--exact-givens",
            "--grouped",
            "--sources",
            "--help",
            "--version",
            "0:",
            "1:",
            "2:",
        ] {
            assert!(help.contains(phrase), "{phrase} missing in {help}");
        }
    }
    for flag in ["-V", "--version"] {
        let output = cli(&[flag]);
        assert!(output.status.success());
        assert!(output.stderr.is_empty());
        assert_eq!(
            output.stdout,
            concat!("eventcore-check ", env!("CARGO_PKG_VERSION"), "\n").as_bytes()
        );
    }
}

#[test]
fn invalid_options_are_usage_errors_not_input_errors() {
    // Given a misspelling or the wrong number of paths, when invoked,
    // then reject usage before attempting to read any input.
    for args in [
        vec!["--exact-given"],
        vec!["-"],
        vec!["--"],
        vec!["a", "b"],
        vec!["a", "--bad"],
        vec!["--", "a", "--help"],
    ] {
        let output = cli(&args);
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        assert!(
            String::from_utf8_lossy(&output.stderr).starts_with("usage:"),
            "{output:?}"
        );
    }
}

#[test]
fn flags_may_follow_the_path_and_double_dash_protects_a_leading_dash() {
    // Given a real model whose file name looks like an option,
    let dir = std::env::temp_dir().join(format!("ec-dash-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("--help"), MODEL).unwrap();
    // When passing the same flags before and after an ordinary path,
    let execute = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_eventcore-check"))
            .current_dir(&dir)
            .args(args)
            .output()
            .unwrap()
    };
    let escaped = execute(&["--sources", "--", "--help"]);
    let trailing = execute(&["./--help", "--sources"]);
    fs::remove_dir_all(dir).unwrap();
    // Then both checks see the model and enable source output.
    assert!(escaped.status.success(), "{escaped:?}");
    assert!(trailing.status.success(), "{trailing:?}");
    assert_eq!(escaped.stdout, trailing.stdout);
    assert!(String::from_utf8_lossy(&escaped.stdout).contains("Source candidates"));
}

#[test]
fn sources_show_escaped_initial_and_direct_support_not_proof() {
    // Given a model with an initial view, a command and an updated view,
    // when sources are requested, only stdout gains candidate lines.
    let plain = run(MODEL, &[]);
    let result = run(MODEL, &["--sources"]);
    assert!(result.status.success(), "{result:?}");
    assert!(result.stderr.is_empty());
    let stdout = String::from_utf8(result.stdout).unwrap();
    assert!(stdout.contains("not proof of actual use"));
    assert!(stdout.contains(r#"save \"card\""#));
    assert!(stdout.contains("Card.title: candidate in explicit initial observation"));
    assert!(stdout.contains("candidate in When Save.title"));
    assert!(stdout.contains("candidate in Given[0] Saved.title"));
    assert_eq!(stdout.matches("source: ").count(), 3);
    assert!(!stdout.contains("private-title"));
    assert!(!stdout.contains("truncated"));
    assert!(
        !String::from_utf8(plain.stdout)
            .unwrap()
            .contains("candidate")
    );
}

#[test]
fn origins_and_derivations_answer_only_the_declared_questions() {
    // Given a screen and a computed property, neither inferable from the names,
    let model = "apiVersion: teml.org/v-beta-001
screens: [Desk, Tablet]
slices:
  - Issue:
      trigger: {screen: Desk, x-eventcore-origins: {issued: entered, copy: displayed}}
      command: {Issue: {issued: date, copy: s}}
      events: [{Issued: {copy: s, due: date}}]
      x-eventcore-derived: {Issued: {due: [issued]}}
      specs:
        - name: two weeks
          when: {Issue: {issued: '2027-01-01', copy: c1}}
          then: [{Issued: {copy: c1, due: '2027-01-15'}}]
        - name: another loan
          when: {Issue: {issued: '2027-02-01', copy: c2}}
          then: [{Issued: {copy: c2, due: '2027-02-15'}}]";
    // When both questions have explicit answers, then CI can pass and inspect them.
    let result = run(model, &["--sources", "--exact-givens"]);
    assert!(result.status.success(), "{result:?}");
    let out = String::from_utf8(result.stdout).unwrap();
    assert_eq!(
        out.matches("declared derivation from When Issue.issued")
            .count(),
        2
    );
    assert!(out.contains("screen:Desk (entered)"));
    for (from, to, expected) in [
        (", copy: displayed", "", "origin of Issue.copy unresolved"),
        (
            "trigger: {screen:",
            "trigger: [{screen:",
            "screen:Tablet: origin of",
        ),
        ("issued: date", "issued: date?", "missing derivation input"),
        ("due: '2027-02-15'", "due: 12", "incompatible example type"),
    ] {
        let mut changed = model.replace(from, to);
        if to.starts_with("trigger:") {
            changed = changed.replace("displayed}}", "displayed}}, {screen: Tablet}]");
        } else if to.ends_with('?') {
            changed = changed.replace("issued: '2027-02-01', ", "");
        }
        let output = run(&changed, &[]);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(expected),
            "{output:?}"
        );
    }
    // Then misspellings and empty declarations cannot silently disable checks.
    for (from, to) in [
        ("copy: displayed", "copy: unknown"),
        ("copy: displayed", "copies: observed"),
        ("screen: Desk", "system: Desk"),
        ("due: [issued]", "due: []"),
        ("due: [issued]", "due: [unknown]"),
        ("due: [issued]", "late: [issued]"),
        ("{Issued: {due:", "{Missing: {due:"),
    ] {
        assert_eq!(
            run(&model.replace(from, to), &[]).status.code(),
            Some(2),
            "{to}"
        );
    }
}

#[test]
fn a_screen_reading_a_view_cannot_declare_command_input_origins() {
    // Given a reader, not a command trigger,
    let model = MODEL
        .replace("systems: [Board]", "systems: [Board]\nscreens: [Desk]")
        .replace(
            "view: Card",
            "view: Card\n      readBy: [{screen: Desk, x-eventcore-origins: {title: entered}}]",
        );
    // When the reader claims an input origin, then reject the misplaced declaration.
    let output = run(&model, &[]);
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("requires a screen trigger"));
}

#[test]
fn sources_disclose_truncation_without_failing_the_model() {
    // Given one more direct copy than the report can display,
    let fields = |value: &str| {
        (0..501)
            .map(|i| format!("key{i}: {value}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let model = format!(
        "apiVersion: teml.org/v-beta-001
systems: [Board]
slices:
  - Save:
      trigger: {{system: Board}}
      command: {{Save: {{{schema}}}}}
      events: [{{Saved: {{{schema}}}}}]
      specs:
        - name: wide
          given: []
          when: {{Save: {{{data}}}}}
          then: [{{Saved: {{{data}}}}}]
",
        schema = fields("int"),
        data = fields("1")
    );
    // When the report is printed, then the cap is visible and not a finding.
    let result = run(&model, &["--sources"]);
    assert!(result.status.success(), "{result:?}");
    let stdout = String::from_utf8(result.stdout).unwrap();
    assert_eq!(stdout.matches("source: ").count(), 500);
    assert!(stdout.contains("truncated: true"));
    assert!(result.stderr.is_empty());
}

#[test]
fn sources_preserve_exact_given_failures_and_grouping() {
    // Given a locally supported view whose exact history was never produced,
    let model = MODEL
        .replace(
            "given: [{Saved: {title: private-title}}]",
            "given: [{Saved: {title: other}}]",
        )
        .replace("Card: {title: private-title}", "Card: {title: other}");
    // When sources accompany grouped findings, then the failure is unchanged.
    let plain = run(&model, &["--exact-givens", "--grouped"]);
    let result = run(&model, &["--grouped", "--sources", "--exact-givens"]);
    assert_eq!(result.status.code(), Some(1));
    assert_eq!(result.stderr, plain.stderr);
    assert!(
        String::from_utf8(result.stderr)
            .unwrap()
            .contains("no grounded Then")
    );
    let stdout = String::from_utf8(result.stdout).unwrap();
    assert!(stdout.contains("candidate in Given[0] Saved.title"));
    assert!(stdout.contains("1 distinct messages"));
    assert!(stdout.contains("1 findings"));
}
