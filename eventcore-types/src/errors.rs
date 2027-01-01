use thiserror::Error;

use crate::store::EventStoreError;

/// The error inside a [`CommandError::BusinessRuleViolation`] that was built
/// from a string.
///
/// `CommandError::from` wraps a `String` or `&str` in this type, which is what
/// `Err("message".into())` and the string forms of the `require!` macro in the
/// `eventcore` crate produce. Use [`Self::as_str`] to borrow the original
/// message without formatting it. Code that must tell one
/// refusal from another should return a typed error through
/// [`CommandError::business_rule_violated`] and downcast to that type, not
/// match on this type's text.
///
/// # Examples
///
/// ```
/// use eventcore_types::{BusinessRuleMessage, CommandError};
///
/// let error: CommandError = "the copy is not on the shelf".into();
///
/// let CommandError::BusinessRuleViolation(source) = &error else {
///     unreachable!("a string converts into a business rule violation");
/// };
/// let message = source.downcast_ref::<BusinessRuleMessage>().unwrap();
/// assert_eq!(message.as_str(), "the copy is not on the shelf");
/// assert_eq!(error.to_string(), "the copy is not on the shelf");
/// ```
#[derive(Debug, Error)]
#[error("{0}")]
pub struct BusinessRuleMessage(String);

impl BusinessRuleMessage {
    /// Borrows the message supplied when the command refused the request.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Why a command did not complete.
///
/// `execute` in the `eventcore` crate returns this type, and
/// [`CommandLogic::handle`](crate::CommandLogic::handle) returns it to refuse a
/// command. The four variants sort failures by who has to act next: the user
/// ([`BusinessRuleViolation`](Self::BusinessRuleViolation)), the caller's
/// retry policy ([`ConcurrencyError`](Self::ConcurrencyError)), an operator
/// ([`EventStoreError`](Self::EventStoreError)), or a programmer
/// ([`ValidationError`](Self::ValidationError)).
///
/// The executor retries one condition only, a version conflict reported by
/// the append, and reports it as `ConcurrencyError` once the retry policy is
/// exhausted. An empty append checks a no-op or a multi-stream refusal;
/// a conflict there also discards the decision. Other store errors end
/// execution immediately.
///
/// The guide chapter
/// [Errors](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/concepts/errors.md)
/// shows how a caller turns each variant into a response.
///
/// # Examples
///
/// A typed refusal, and how a caller recovers it:
///
/// ```
/// use eventcore_types::CommandError;
///
/// #[derive(Debug, PartialEq, thiserror::Error)]
/// enum LibraryError {
///     #[error("the member already has three open loans")]
///     LoanLimitReached,
/// }
///
/// impl From<LibraryError> for CommandError {
///     fn from(error: LibraryError) -> Self {
///         CommandError::business_rule_violated(error)
///     }
/// }
///
/// fn check_loan_limit(open_loans: usize) -> Result<(), CommandError> {
///     if open_loans >= 3 {
///         return Err(LibraryError::LoanLimitReached.into());
///     }
///     Ok(())
/// }
///
/// let error = check_loan_limit(3).unwrap_err();
/// let refusal = match &error {
///     CommandError::BusinessRuleViolation(source) => source.downcast_ref::<LibraryError>(),
///     _ => None,
/// };
/// assert_eq!(refusal, Some(&LibraryError::LoanLimitReached));
/// assert_eq!(error.to_string(), "the member already has three open loans");
/// ```
#[derive(Error, Debug)]
pub enum CommandError {
    /// The command was refused because a business rule does not allow it.
    ///
    /// This is the ordinary way for
    /// [`handle`](crate::CommandLogic::handle) to say no. The boxed value is
    /// the application's own error, or a [`BusinessRuleMessage`] when the
    /// refusal was built from a string, and the variant displays as that
    /// error's message with no prefix. A refusal records no events. For a
    /// multi-stream decision the executor returns it only after validating
    /// the versions it read. Show the reason to whoever issued the
    /// command, and use `downcast_ref` on the box to recover a typed error.
    #[error(transparent)]
    BusinessRuleViolation(Box<dyn std::error::Error + Send + Sync>),

    /// Every attempt the retry policy allowed ended in a version conflict.
    ///
    /// Another writer changed one of the command's streams between this
    /// command's read and its append, on the first attempt and on each retry.
    /// The number is the retry limit of the policy that was exhausted, which
    /// is zero when the policy allows no retries. A conflict that a retry
    /// resolved is never reported. Nothing was written, so the command can be
    /// executed again later, or the caller can report that the system is
    /// busy.
    #[error("concurrency conflict after {0} retry attempts")]
    ConcurrencyError(u32),

    /// The event store failed, or the write could not be built.
    ///
    /// The executor wraps every [`EventStoreError`] other than a version
    /// conflict from the append in this variant and returns it without a
    /// retry. [`StoreFailure`](EventStoreError::StoreFailure) is an
    /// infrastructure failure that may be temporary;
    /// [`DeserializationFailed`](EventStoreError::DeserializationFailed),
    /// [`SerializationFailed`](EventStoreError::SerializationFailed) and
    /// [`UndeclaredStream`](EventStoreError::UndeclaredStream) are defects in
    /// the application that recur until the code changes. Follow
    /// [`std::error::Error::source`] to the store error and then its backend
    /// cause, if present. Keep those diagnostics private and report a generic
    /// failure to the user.
    ///
    /// A `StoreFailure` raised while the append was committing leaves the
    /// outcome unknown: the events may or may not have been stored, so
    /// executing the command again is safe only if the command is idempotent.
    #[error("event store error: {0}")]
    EventStoreError(#[source] EventStoreError),

    /// A command exceeded its stream budget or failed validation.
    ///
    /// When a command exceeds `RetryPolicy::max_streams`, the message names
    /// the limit and the first excess stream. The executor does not call
    /// `handle` or append. This variant also comes from the default
    /// implementations of
    /// [`serialize_command_state_snapshot`](crate::CommandLogic::serialize_command_state_snapshot)
    /// and
    /// [`deserialize_command_state_snapshot`](crate::CommandLogic::deserialize_command_state_snapshot),
    /// which a command reaches by declaring a snapshot ID without overriding
    /// them. Application code may return it from those methods when stored
    /// state cannot be read, and from `handle` for a command that should never
    /// have been constructed. A snapshot deserialization error triggers a
    /// full replay instead of failing the command. A serialization error
    /// stops execution. The string is a description for a log.
    #[error("validation error: {0}")]
    ValidationError(String),
}

impl CommandError {
    /// Wraps an application error as a
    /// [`BusinessRuleViolation`](Self::BusinessRuleViolation).
    ///
    /// Call this from a `From<YourError> for CommandError` implementation so
    /// that the typed error works with `?`, `.into()` and `require!`. The
    /// caller of `execute` gets the same value back by downcasting.
    pub fn business_rule_violated(error: impl std::error::Error + Send + Sync + 'static) -> Self {
        CommandError::BusinessRuleViolation(Box::new(error))
    }
}

impl From<String> for CommandError {
    /// Converts a message into a
    /// [`BusinessRuleViolation`](CommandError::BusinessRuleViolation) that
    /// carries a [`BusinessRuleMessage`].
    fn from(message: String) -> Self {
        CommandError::BusinessRuleViolation(Box::new(BusinessRuleMessage(message)))
    }
}

impl From<&str> for CommandError {
    /// Converts a message into a
    /// [`BusinessRuleViolation`](CommandError::BusinessRuleViolation) that
    /// carries a [`BusinessRuleMessage`].
    fn from(message: &str) -> Self {
        CommandError::BusinessRuleViolation(Box::new(BusinessRuleMessage(message.to_string())))
    }
}
