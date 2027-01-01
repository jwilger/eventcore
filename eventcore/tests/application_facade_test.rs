//! Application code in these examples imports neither eventcore-types nor SQLx.

use std::num::NonZeroU32;

use eventcore::{
    BackoffMultiplier, BackoffMultiplierError, BusinessRuleMessage, CommandError,
    CommandStateSnapshotId, CommandStateSnapshotIdError, Event, EventStore, EventStoreError,
    MaxConsecutiveFailures, MaxRetryAttempts, NewEvents, ProjectionConfig, RetryCount,
    StreamDeclarations, StreamDeclarationsError, StreamId, StreamIdError, StreamPattern,
    StreamPatternError, StreamPrefix, StreamPrefixError, collect_events,
};
use eventcore_memory::InMemoryEventStore;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Returned(StreamId);

impl Event for Returned {
    fn stream_id(&self) -> &StreamId {
        &self.0
    }
    fn event_type_name() -> &'static str {
        "Returned"
    }
}

#[tokio::test]
async fn direct_reads_and_projection_settings_need_only_the_facade() -> Result<(), EventStoreError>
{
    // Given a store and a projection with explicit retry settings,
    let store = InMemoryEventStore::new();
    let _config = ProjectionConfig::default()
        .event_retry_max_attempts(MaxRetryAttempts::new(3))
        .event_retry_backoff_multiplier(BackoffMultiplier::try_new(2.0).unwrap())
        .max_consecutive_poll_failures(MaxConsecutiveFailures::new(NonZeroU32::MIN));
    // When the application reads a stream before the first write,
    let events = store
        .read_stream::<Returned>(StreamId::try_new("copy-1").unwrap())
        .await?;
    // Then the result is empty and retry counts use the same public vocabulary.
    assert!(collect_events(events).await?.is_empty());
    assert!(RetryCount::new(1) < RetryCount::new(3));
    Ok(())
}

#[cfg(feature = "macros")]
#[test]
fn commands_use_the_underlying_stream_without_cloning_domain_ids() {
    use eventcore::{Command, CommandStreams, StreamIdentity};

    // Given two non-Clone domain identifiers and a generic command
    #[derive(StreamIdentity)]
    struct CopyId(StreamId);
    #[derive(StreamIdentity)]
    struct LoanId {
        copy: CopyId,
    }
    struct MemberId(StreamId);
    impl StreamIdentity for MemberId {
        fn as_stream_id(&self) -> &StreamId {
            &self.0
        }
    }
    #[derive(Command)]
    struct Lend<T: StreamIdentity> {
        #[stream]
        loan: LoanId,
        #[stream]
        member: T,
        #[stream]
        copy: StreamId,
    }
    let copy = StreamId::try_new("copy-1").unwrap();
    let member = StreamId::try_new("member-2").unwrap();
    let command = Lend {
        loan: LoanId {
            copy: CopyId(copy.clone()),
        },
        member: MemberId(member.clone()),
        copy: copy.clone(),
    };

    // When the command declares both wrappers and the duplicate raw ID
    let streams = command.stream_declarations();

    // Then first occurrence wins even across different field types.
    assert_eq!(streams.iter().collect::<Vec<_>>(), [&copy, &member]);
    assert_eq!(command.loan.as_stream_id(), &copy);
}

#[test]
fn validation_errors_can_be_named_and_matched() {
    // Given invalid inputs, when each constructor rejects one,
    let id: StreamIdError = StreamId::try_new("*").unwrap_err();
    let _: StreamPrefixError = StreamPrefix::try_new("").unwrap_err();
    let _: StreamPatternError = StreamPattern::try_new("[").unwrap_err();
    let _: CommandStateSnapshotIdError = CommandStateSnapshotId::try_new("").unwrap_err();
    let _: BackoffMultiplierError = BackoffMultiplier::try_new(0.5).unwrap_err();
    // Then callers can distinguish the causes without parsing text.
    assert!(matches!(id, StreamIdError::PredicateViolated));
    assert!(matches!(
        StreamDeclarations::try_from_streams([]),
        Err(StreamDeclarationsError::Empty)
    ));
}

#[test]
fn rejected_decisions_expose_the_original_message() {
    // Given a command decision that rejects a second return,
    fn decide(already_returned: bool) -> Result<NewEvents<Returned>, CommandError> {
        eventcore::require!(!already_returned, "copy already returned");
        Ok(NewEvents::default())
    }
    // When a test unwraps the error, the success type supplies Debug.
    let CommandError::BusinessRuleViolation(source) = decide(true).unwrap_err() else {
        panic!("expected a business refusal");
    };
    // Then the original message is available by reference.
    assert_eq!(
        source
            .downcast_ref::<BusinessRuleMessage>()
            .unwrap()
            .as_str(),
        "copy already returned"
    );
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn postgres_pool_and_error_types_match_the_public_signatures() {
    use eventcore::postgres::{
        Error, MigrateError, PgPool, Pool, Postgres, PostgresEventStore, Transaction,
    };

    // Given a closed pool (no server required),
    let pool: PgPool = Pool::<Postgres>::connect_lazy("postgres://localhost/library").unwrap();
    pool.close().await;
    let store = PostgresEventStore::from_pool(pool.clone());
    // When startup and transaction acquisition fail,
    let ping: Result<(), Error> = store.try_ping().await;
    let migration: Result<(), MigrateError> = store.try_migrate().await;
    let transaction: Result<Transaction<'_, Postgres>, Error> = pool.begin().await;
    // Then the application can match on the backend's actual driver errors.
    assert!(matches!(ping, Err(Error::PoolClosed)));
    assert!(matches!(
        migration,
        Err(MigrateError::Execute(Error::PoolClosed))
    ));
    assert!(matches!(transaction, Err(Error::PoolClosed)));
}
