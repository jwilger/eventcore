//! Examples for `how-to/web-handlers.md`.
//!
//! No web framework is involved. `lend_copy` and `get_copy` are the functions
//! a framework's handlers would call; `Response` stands in for whatever the
//! framework returns.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use chrono::NaiveDate;
use eventcore::{
    BackoffStrategy, CommandError, DelayMilliseconds, ProjectionConfig, RetryPolicy, StreamId,
    execute, run_projection,
};
use eventcore_memory::InMemoryEventStore;
use eventcore_testing::{ChaosConfig, ChaosEventStoreExt, DeterministicConflictStore};
use eventcore_types::{EventStore, EventStoreError};

use crate::library::{
    Availability, Catalog, CatalogProjector, LendCopy, LibraryError, LibraryEvent,
};
use crate::support::{acquire, copy_stream, date, join, member_stream, recorded, wait_for};

// ANCHOR: app
/// Everything a request handler needs, built once at startup and shared by
/// reference across requests.
pub(crate) struct App<S> {
    store: S,
    retry: RetryPolicy,
    catalog: Catalog,
}
// ANCHOR_END: app

impl<S> App<S> {
    fn new(store: S) -> Self {
        Self {
            store,
            retry: RetryPolicy::new().backoff_strategy(BackoffStrategy::Fixed {
                delay_ms: DelayMilliseconds::new(1),
            }),
            catalog: Arc::new(RwLock::new(HashMap::new())),
        }
    }
}

/// What the framework hands over after decoding the request body and headers.
pub(crate) struct LendRequest {
    copy_barcode: String,
    member_number: String,
    idempotency_key: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Response {
    status: u16,
    body: String,
}

impl Response {
    fn new(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            body: body.into(),
        }
    }
}

// ANCHOR: parse
impl LendRequest {
    /// Turns raw input into a command, or says what is wrong with the input.
    /// `today` comes from the handler, which is where the clock is read.
    fn into_command(self, today: NaiveDate) -> Result<LendCopy, String> {
        let copy = StreamId::try_new(format!("copy-{}", self.copy_barcode))
            .map_err(|error| format!("copy barcode: {error}"))?;
        let member = StreamId::try_new(format!("member-{}", self.member_number))
            .map_err(|error| format!("member number: {error}"))?;
        if self.idempotency_key.trim().is_empty() {
            return Err("an idempotency key is required".to_string());
        }
        Ok(LendCopy {
            copy,
            member,
            today,
            request: self.idempotency_key,
        })
    }
}
// ANCHOR_END: parse

// ANCHOR: lend_handler
pub(crate) async fn lend_copy<S: EventStore>(
    app: &App<S>,
    request: LendRequest,
    today: NaiveDate,
) -> Response {
    let command = match request.into_command(today) {
        Ok(command) => command,
        Err(problem) => return Response::new(400, problem),
    };

    match execute(&app.store, command, app.retry.clone()).await {
        Ok(_) => Response::new(201, "lent"),
        Err(error) => error_response(&error),
    }
}
// ANCHOR_END: lend_handler

// ANCHOR: error_response
fn error_response(error: &CommandError) -> Response {
    match error {
        // The command ran and said no. Which "no" decides the status.
        CommandError::BusinessRuleViolation(rule) => match rule.downcast_ref::<LibraryError>() {
            Some(LibraryError::NotAMember) => Response::new(404, rule.to_string()),
            Some(LibraryError::CopyNotOnShelf | LibraryError::CopyReservedForAnotherMember) => {
                Response::new(409, rule.to_string())
            }
            _ => Response::new(422, rule.to_string()),
        },
        // Every attempt lost a race for the streams. Nothing was written and
        // the same request may succeed a moment later.
        CommandError::ConcurrencyError(_) => Response::new(503, "busy, try again"),
        // The store reported a failure without saying why.
        CommandError::EventStoreError(EventStoreError::StoreFailure { .. }) => {
            Response::new(503, "storage unavailable, try again")
        }
        // Anything else from the store, or a validation error, is a defect
        // in this service: an event that no longer deserializes, for example.
        CommandError::EventStoreError(_) | CommandError::ValidationError(_) => {
            Response::new(500, "internal error")
        }
    }
}
// ANCHOR_END: error_response

// ANCHOR: read_handler
pub(crate) fn get_copy<S>(app: &App<S>, barcode: &str) -> Response {
    let Ok(copy) = StreamId::try_new(format!("copy-{barcode}")) else {
        return Response::new(400, "copy barcode is not valid");
    };
    let catalog = app.catalog.read().expect("catalog lock");
    match catalog.get(&copy) {
        None => Response::new(404, "no such copy"),
        Some(entry) => match &entry.availability {
            Availability::OnShelf => Response::new(200, format!("{}: on the shelf", entry.title)),
            Availability::Out { due } => {
                Response::new(200, format!("{}: out, due {due}", entry.title))
            }
            Availability::Reserved => Response::new(200, format!("{}: reserved", entry.title)),
        },
    }
}
// ANCHOR_END: read_handler

// ANCHOR: lend_then_wait
/// Lends a copy and, on success, holds the response until the catalog shows
/// the loan or `patience` runs out.
pub(crate) async fn lend_copy_then_wait<S: EventStore>(
    app: &App<S>,
    request: LendRequest,
    today: NaiveDate,
    patience: Duration,
) -> Response {
    let barcode = request.copy_barcode.clone();
    let response = lend_copy(app, request, today).await;
    if response.status != 201 {
        return response;
    }

    let Ok(copy) = StreamId::try_new(format!("copy-{barcode}")) else {
        return response;
    };
    let caught_up = wait_for(patience, || {
        let catalog = app.catalog.read().expect("catalog lock");
        let entry = catalog.get(&copy)?;
        matches!(entry.availability, Availability::Out { .. }).then_some(())
    })
    .await;

    match caught_up {
        Some(()) => response,
        // The loan is recorded either way; only the read model is behind.
        None => Response::new(202, "lent; the catalog will show it shortly"),
    }
}
// ANCHOR_END: lend_then_wait

fn lend_request(barcode: &str, member: &str, key: &str) -> LendRequest {
    LendRequest {
        copy_barcode: barcode.to_string(),
        member_number: member.to_string(),
        idempotency_key: key.to_string(),
    }
}

fn today() -> NaiveDate {
    date(2026, 3, 2)
}

/// Dune is on the shelf as copy 7; Ada is member 12 and Grace is member 30.
async fn stock<S: EventStore>(store: &S) {
    let _ = acquire(store, "7", "Dune").await;
    let _ = join(store, "12", "Ada").await;
    let _ = join(store, "30", "Grace").await;
}

fn lent_count(events: &[LibraryEvent]) -> usize {
    events
        .iter()
        .filter(|event| matches!(event, LibraryEvent::CopyLent { .. }))
        .count()
}

#[tokio::test]
async fn a_valid_request_records_the_loan() {
    // Given: a copy on the shelf and a member
    let app = App::new(InMemoryEventStore::new());
    stock(&app.store).await;

    // When: a well-formed request asks to lend it on 2 March
    let response = lend_copy(&app, lend_request("7", "12", "req-1"), today()).await;

    // Then: the handler reports creation, and both streams have their event
    // with the due date the command computed
    assert_eq!(response, Response::new(201, "lent"));
    let events: Vec<LibraryEvent> = recorded(&app.store, "audit").await.expect("projection");
    assert_eq!(
        events[3..],
        [
            LibraryEvent::CopyLent {
                copy: copy_stream("7"),
                member: member_stream("12"),
                due: date(2026, 3, 23),
                request: "req-1".to_string(),
            },
            LibraryEvent::LoanOpened {
                member: member_stream("12"),
                copy: copy_stream("7"),
                due: date(2026, 3, 23),
            },
        ]
    );
}

#[tokio::test]
async fn input_that_cannot_become_a_command_is_answered_before_execute() {
    // Given: an empty store
    let app = App::new(InMemoryEventStore::new());

    // When: the barcode contains a character stream IDs reserve
    let response = lend_copy(&app, lend_request("7*", "12", "req-1"), today()).await;

    // Then: the request is answered as malformed
    assert_eq!(response.status, 400);
    assert!(response.body.starts_with("copy barcode:"));
}

#[tokio::test]
async fn each_refusal_maps_to_the_status_chosen_for_its_rule() {
    // Given: one copy on the shelf and two members
    let app = App::new(InMemoryEventStore::new());
    stock(&app.store).await;

    // When: someone who never joined asks for the copy
    let stranger = lend_copy(&app, lend_request("7", "99", "req-1"), today()).await;

    // And: the copy is lent, then requested by another member
    let _ = lend_copy(&app, lend_request("7", "12", "req-2"), today()).await;
    let taken = lend_copy(&app, lend_request("7", "30", "req-3"), today()).await;

    // Then: each refusal carries its own status
    assert_eq!(stranger, Response::new(404, "not a member"));
    assert_eq!(taken, Response::new(409, "the copy is not on the shelf"));
}

#[tokio::test]
async fn retry_exhaustion_becomes_service_unavailable() {
    // Given: a store on which every append loses its race
    let inner = InMemoryEventStore::new();
    stock(&inner).await;
    let app = App::new(DeterministicConflictStore::new(&inner, u32::MAX));

    // When: a valid request arrives
    let response = lend_copy(&app, lend_request("7", "12", "req-1"), today()).await;

    // Then: the caller is told to try again, and nothing was written
    assert_eq!(response, Response::new(503, "busy, try again"));
    let events: Vec<LibraryEvent> = recorded(&inner, "audit").await.expect("projection");
    assert_eq!(lent_count(&events), 0);
}

#[tokio::test]
async fn a_store_failure_becomes_service_unavailable() {
    // Given: a store whose every operation fails
    let app = App::new(
        InMemoryEventStore::new().with_chaos(ChaosConfig::default().with_failure_probability(1.0)),
    );

    // When: a valid request arrives
    let response = lend_copy(&app, lend_request("7", "12", "req-1"), today()).await;

    // Then: the handler reports the outage without leaking its detail
    assert_eq!(
        response,
        Response::new(503, "storage unavailable, try again")
    );
}

#[tokio::test]
async fn a_repeated_request_succeeds_without_lending_twice() {
    // Given: a loan made by request "req-1"
    let app = App::new(InMemoryEventStore::new());
    stock(&app.store).await;
    let first = lend_copy(&app, lend_request("7", "12", "req-1"), today()).await;

    // When: the client, having lost the response, sends the same request again
    let repeat = lend_copy(&app, lend_request("7", "12", "req-1"), today()).await;

    // Then: both answers are the same and the loan was recorded once
    assert_eq!(first.status, 201);
    assert_eq!(repeat.status, 201);
    let events: Vec<LibraryEvent> = recorded(&app.store, "audit").await.expect("projection");
    assert_eq!(lent_count(&events), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_app_serves_requests_on_many_tasks() {
    // Given: one App behind an Arc, as a framework's shared state holds it
    let app = Arc::new(App::new(InMemoryEventStore::new()));
    stock(&app.store).await;
    let _ = acquire(&app.store, "8", "Emma").await;

    // When: two requests are handled on separately spawned tasks
    // ANCHOR: spawned
    let mut handlers = Vec::new();
    for (barcode, member) in [("7", "12"), ("8", "30")] {
        let app = Arc::clone(&app);
        handlers.push(tokio::spawn(async move {
            lend_copy(&app, lend_request(barcode, member, barcode), today()).await
        }));
    }
    // ANCHOR_END: spawned

    // Then: every handler completes with success
    for handler in handlers {
        assert_eq!(handler.await.expect("handler task").status, 201);
    }
}

#[test]
fn the_stores_can_be_shared_across_threads() {
    // Given/When/Then: these bounds are checked by the compiler
    fn shared_by_reference<T: Send + Sync + 'static>() {}
    fn cheap_to_clone<T: Clone>() {}

    shared_by_reference::<InMemoryEventStore>();
    shared_by_reference::<eventcore::sqlite::SqliteEventStore>();
    shared_by_reference::<eventcore::postgres::PostgresEventStore>();
    cheap_to_clone::<eventcore::postgres::PostgresEventStore>();
    shared_by_reference::<eventcore_fs::FileEventStore>();
    cheap_to_clone::<eventcore_fs::FileEventStore>();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_handler_can_wait_for_the_read_model_to_catch_up() {
    // Given: an App whose catalog is kept current by a background projection
    let app = Arc::new(App::new(InMemoryEventStore::new()));
    stock(&app.store).await;
    let projection = tokio::spawn({
        let app = Arc::clone(&app);
        async move {
            run_projection(
                CatalogProjector::new("catalog", Arc::clone(&app.catalog)),
                &app.store,
                ProjectionConfig::default()
                    .continuous()
                    .poll_interval(Duration::from_millis(5))
                    .empty_poll_backoff(Duration::from_millis(5)),
            )
            .await
        }
    });

    // When: a loan is made through the handler that waits
    let response = lend_copy_then_wait(
        &app,
        lend_request("7", "12", "req-1"),
        today(),
        Duration::from_secs(5),
    )
    .await;

    // Then: a read issued straight after the response sees the loan
    assert_eq!(response.status, 201);
    assert_eq!(
        get_copy(&app, "7"),
        Response::new(200, "Dune: out, due 2026-03-23")
    );

    projection.abort();
}

#[tokio::test]
async fn a_read_before_the_projection_runs_is_stale() {
    // Given: a loan recorded while no projection is running
    let app = App::new(InMemoryEventStore::new());
    stock(&app.store).await;

    // When: the handler waits briefly for a catalog nobody is updating
    let response = lend_copy_then_wait(
        &app,
        lend_request("7", "12", "req-1"),
        today(),
        Duration::from_millis(20),
    )
    .await;

    // Then: the write is acknowledged as accepted and the catalog knows nothing yet
    assert_eq!(response.status, 202);
    assert_eq!(get_copy(&app, "7"), Response::new(404, "no such copy"));
}
