use super::{StreamPattern, is_version_rejection, regex_escape};

#[test]
fn only_version_rejections_warrant_rechecking_the_streams() {
    let table = Some("eventcore_events");
    let index = Some("eventcore_events_stream_version_idx");
    let unique = Some("23505");
    assert!(is_version_rejection(unique, table, index, ""));
    assert!(!is_version_rejection(unique, table, Some("app_once"), ""));
    assert!(!is_version_rejection(unique, Some("other"), index, ""));
    assert!(!is_version_rejection(None, table, index, ""));

    let trigger = Some("P0001");
    let message = r#"version_conflict: stream "chapter "A"" expected version 12, actual 13"#;
    assert!(is_version_rejection(trigger, None, None, message));
    assert!(!is_version_rejection(unique, None, None, message));
    for other in [
        "not allowed",
        &message.replace("12", "?"),
        &message.replace("13", "?"),
    ] {
        assert!(!is_version_rejection(trigger, None, None, other));
    }
}

fn glob_to_anchored_regex(pattern: &str) -> String {
    super::glob_to_anchored_regex(&StreamPattern::try_new(pattern).unwrap())
}

#[test]
fn star_translates_to_dot_star_anchored() {
    // '-' is not a regex metacharacter outside a class, so it stays literal.
    assert_eq!(glob_to_anchored_regex("account-*"), "^account-.*$");
}

#[test]
fn question_mark_translates_to_dot() {
    assert_eq!(glob_to_anchored_regex("account-?"), "^account-.$");
}

#[test]
fn character_class_is_preserved() {
    assert_eq!(
        glob_to_anchored_regex("account-[0-9]*"),
        r"^account-[\U00000030-\U00000039].*$"
    );
}

#[test]
fn negated_character_class_uses_caret() {
    assert_eq!(
        glob_to_anchored_regex("account-[!0-9]"),
        r"^account-[^\U00000030-\U00000039]$"
    );
}

#[test]
fn glob_class_equates_literal_separators_only_on_windows() {
    for separator in ['/', '\\'] {
        assert_eq!(super::glob_class(&[separator], false, true), r"[/\\]");
        assert_eq!(
            super::glob_class(&[separator], false, false),
            format!(r"[\U{:08x}]", separator as u32)
        );
    }
}

#[test]
fn literal_regex_metacharacters_are_escaped() {
    // A literal '.' in the glob must not become a regex wildcard, and other
    // regex metacharacters must be escaped to prevent injection.
    assert_eq!(glob_to_anchored_regex("a.c+(d)"), "^a\\.c\\+\\(d\\)$");
}

#[test]
fn regex_escape_escapes_all_metacharacters() {
    assert_eq!(
        regex_escape(".^$*+?()[]{}|\\"),
        "\\.\\^\\$\\*\\+\\?\\(\\)\\[\\]\\{\\}\\|\\\\"
    );
}
