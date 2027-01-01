// ANCHOR: errors
//! The rules the library refuses to break, and how a caller tells them apart.

use eventcore::CommandError;

/// A business rule that a command refused to break.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LibraryError {
    #[error("already a member")]
    AlreadyAMember,
    #[error("this copy is already in the library")]
    CopyAlreadyAcquired,
    #[error("not a member")]
    NotAMember,
    #[error("the copy is not on the shelf")]
    CopyNotOnShelf,
    #[error("the copy is reserved for another member")]
    CopyReservedForAnotherMember,
    #[error("the member already has three open loans")]
    LoanLimitReached,
    #[error("the library does not own this copy")]
    UnknownCopy,
    #[error("the copy is on the shelf and can be borrowed now")]
    CopyOnShelf,
    #[error("the member is already waiting for this copy")]
    AlreadyWaiting,
    #[error("the copy is not out")]
    CopyNotOut,
}

impl From<LibraryError> for CommandError {
    fn from(error: LibraryError) -> Self {
        CommandError::business_rule_violated(error)
    }
}
// ANCHOR_END: errors

// ANCHOR: refusal
/// The rule a command refused to break, if a refusal is what the error is.
pub fn refusal(error: &CommandError) -> Option<&LibraryError> {
    match error {
        CommandError::BusinessRuleViolation(source) => source.downcast_ref::<LibraryError>(),
        _ => None,
    }
}
// ANCHOR_END: refusal

// ANCHOR: desk_message
/// What the desk terminal shows after a command.
pub fn desk_message(outcome: &Result<(), CommandError>) -> String {
    match outcome {
        Ok(()) => "Done.".to_string(),
        Err(CommandError::BusinessRuleViolation(rule)) => format!("Not allowed: {rule}."),
        Err(CommandError::ConcurrencyError(retries)) => {
            format!("Still busy after {retries} retries. Try again.")
        }
        Err(CommandError::EventStoreError(_) | CommandError::ValidationError(_)) => {
            "The system could not complete this. Call for help.".to_string()
        }
    }
}
// ANCHOR_END: desk_message
