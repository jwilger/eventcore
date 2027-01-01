//! Checks the claim in "Design guidelines" that a validated type in an event
//! is part of the event's stored format.

use nutype::nutype;

/// A title as a later version of the application might tighten it.
#[nutype(
    sanitize(trim),
    validate(not_empty, len_char_max = 200),
    derive(Debug, PartialEq, Deserialize)
)]
struct Title(String);

#[test]
fn a_validated_type_refuses_stored_data_that_breaks_its_rule() {
    // Given: two payloads written before the rule existed, one of them blank
    let valid = "\"Dune\"";
    let blank = "\"   \"";

    // When: each is deserialized into the validated type
    let kept = serde_json::from_str::<Title>(valid);
    let lost = serde_json::from_str::<Title>(blank);

    // Then: the rule runs during deserialization, and the blank one is lost
    assert_eq!(kept.ok().map(Title::into_inner), Some("Dune".to_string()));
    assert!(lost.is_err());
}
