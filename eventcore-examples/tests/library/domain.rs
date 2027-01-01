// ANCHOR: stream_ids
//! How the library names its streams.

use eventcore::StreamId;

/// A member number or barcode that cannot be part of a stream ID.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0:?} cannot be used as a member number or barcode")]
pub struct InvalidIdentifier(pub String);

/// The stream that holds one member's history.
pub fn try_member_stream(member_number: &str) -> Result<StreamId, InvalidIdentifier> {
    StreamId::try_new(format!("member-{member_number}"))
        .map_err(|_| InvalidIdentifier(member_number.to_string()))
}

/// The stream that holds one physical copy's history, named by its barcode.
pub fn try_copy_stream(barcode: &str) -> Result<StreamId, InvalidIdentifier> {
    StreamId::try_new(format!("copy-{barcode}")).map_err(|_| InvalidIdentifier(barcode.to_string()))
}

/// The stream of a member whose number is written in the program itself.
pub fn member_stream(member_number: &str) -> StreamId {
    try_member_stream(member_number).expect("a valid member number")
}

/// The stream of a copy whose barcode is written in the program itself.
pub fn copy_stream(barcode: &str) -> StreamId {
    try_copy_stream(barcode).expect("a valid barcode")
}
// ANCHOR_END: stream_ids
