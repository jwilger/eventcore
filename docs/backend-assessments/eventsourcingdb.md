# EventSourcingDB — #245

**Defer first-party support; no supported version.** [Server 1.3.0](https://www.eventfoundation.io/docs/eventsourcingdb/changelog), HTTP v2 and [Rust `eventsourcingdb` 4.2.6](https://docs.rs/crate/eventsourcingdb/4.2.6/source/src/client.rs) warrant a community experiment. A single query validated empty decisions without a second event store. But a write refusal does **not** supply the actual version at rejection, and counting 20,000 events on the server took about 28 ms per guarded append versus 1 ms with a known head. A first-party adapter would need a conflict policy and a way to recover head tokens efficiently.

## Mapping and validation

Reserve `/ec/<encoded-id>` with exclusive adapter writes. Pack each Unicode scalar of the validated ID into 21 bits, pad the final byte with zeros and use unpadded base64url. Require canonical round trips. Even 255 maximum-width characters take 894 encoded characters, within the [subject grammar and 1,024-character limit](https://www.eventfoundation.io/docs/eventsourcingdb/subjects). Use exact, nonrecursive subjects for commands. For each [candidate](https://www.eventfoundation.io/docs/eventsourcingdb/api/write-events) use a stable source URI, a valid fixed type such as `io.eventcore.envelope.v1` and object `data` containing the original `event_type` and `event_data.get()` as **strings**. Replay the inner JSON text unchanged, including scalars, and route on the inner type. Reject malformed envelopes; never silently discard them. Respect [64 KiB stored events and 10 MiB writes](https://www.eventfoundation.io/docs/eventsourcingdb/limits); never split an atomic batch.

**Nonempty:** `Client::write_events` sends ordered candidates and [preconditions](https://docs.rs/crate/eventsourcingdb/4.2.6/source/src/client/precondition.rs) together. The [server checks them atomically](https://www.eventfoundation.io/docs/eventsourcingdb/preconditions) across subjects. Include every expected count, even for subjects receiving nothing. Two options:

- `is_subject_pristine` for zero; otherwise `is_subject_on_event_id` for the head **known to correspond to that count**. Global IDs are not subject versions. [StreamWrites](../../eventcore-types/src/store.rs) supplies counts, not tokens. Read and count the exact history, retaining the last ID, or use a verified immutable `(subject,count) → ID` cache with a cold-read fallback. Reject mismatches before writing; checking a freshly fetched head without comparing counts accepts stale decisions. The atomic head checks catch subsequent races.
- `is_eventql_query_true` per participant, e.g. `FROM e IN events WHERE e.subject == "/ec/abc" PROJECT INTO COUNT() == 7` (illustrative subject). [EventQL](https://www.eventfoundation.io/docs/eventsourcingdb/eventql) returns zero on empty input and can count exact-subject index IDs without fetching payloads. This avoids token lookup, not necessarily a history scan. Other writes wait; **all** EventQL guards together have five seconds. A timeout is not a conflict.

**Zero candidates:** [events-missing](https://www.eventfoundation.io/docs/eventsourcingdb/errors/events-missing) precedes precondition evaluation on `events: []`. Instead use one `Client::run_eventql_query` with `FROM e IN events PROJECT INTO { a: COUNT(e.subject == "/ec/A"), b: COUNT(e.subject == "/ec/B") }` substituting encoded subjects. [One query sees one state at start](https://www.eventfoundation.io/docs/eventsourcingdb/api/run-eventql-query); compare all counts there, including zeros. This is the validation instant, not a promise about later writes. Expect a store scan. For oversized queries, one [recursive `/ec` read](https://www.eventfoundation.io/docs/eventsourcingdb/api/read-events) also fixes its upper bound at start: initialize all counts to zero and fold to successful end. Never split into independent snapshots or append a dummy.

**Conflict precision:** v2 may return HTTP 200 with an error item. [Precondition-violated](https://www.eventfoundation.io/docs/eventsourcingdb/errors/precondition-violated) identifies a zero-based index, not a count. Use the same guard family throughout a batch to preserve first-mismatch order: [native preconditions run before EventQL](https://www.eventfoundation.io/docs/eventsourcingdb/preconditions), even when listed later. Keep the request-index → `(stream_id, expected)` mapping; inspect [`ClientError::DbApiError` and `details`](https://docs.rs/crate/eventsourcingdb/4.2.6/source/src/error.rs). Require v2 rather than assuming the SDK's v1 fallback has these details. A fresh count can report 9 after rejection at 8. For exact rejection-time `VersionConflict`, request upstream count details. An alternative would require accepting a later validation instant **within the call**. First verify the entire expected set at one snapshot before attempting the write, even with EventQL: an arbitrary expected count could be ahead of the current count and become valid after rejection. Once every count has matched, an append-only mismatch persists. After refusal, recheck **all** participants in one new snapshot in guard order and report the first mismatch there, since an earlier guard may now also be stale. That yields a real `(stream_id, expected, actual)` with no writes by this call, not necessarily the original rejection. Fail closed if unverifiable; never retry `OutcomeUnknown` as a conflict.

## Projection and evidence

[Serialized atomic writes, committed-only visibility and gapless global IDs](https://www.eventfoundation.io/docs/eventsourcingdb/consistency-guarantees) give a prefix: a write not yet visible at the read snapshot cannot later insert below its last ID. Read `/ec` recursively, chronological, with [exclusive lower bound](https://docs.rs/crate/eventsourcingdb/4.2.6/source/src/client/request_options.rs) on the last processed ID. Parse decimal IDs numerically into UUID integers (ID 0 is not absence). Apply decoded stream/type filters before the page limit; continue past nonmatches. Expect redelivery after crashes; rebuild after incompatible restores.

Commands need only the event server. For projections, one option adds a transactional read-model database such as PostgreSQL. Keep one durable row per projector with the checkpoint, owner, monotonically increasing epoch and lease expiry. Acquire an absent or expired lease atomically, incrementing the epoch on takeover; never reset the epoch on release. Renew only while the owner and epoch match and the database clock says the lease is live. Treat a lost renewal or connection as loss of authority. Guard every checkpoint update with the same conditions and roll back the read-model transaction if no row matches. That fences a former leader even if it resumes after takeover. Effects outside this transaction still need idempotency. This is a design, not tested leadership support.

## Server results (1.3.0, HTTP v2)

Run `python3 docs/backend-assessments/eventsourcingdb-probe.py` from the repository root with Python 3.11+ and Docker. The [probe](eventsourcingdb-probe.py) starts four temporary, loopback-only containers in sequence, each with at most 20,078 committed events, below the [evaluation limit](https://www.eventfoundation.io/docs/eventsourcingdb/limits). It uses `QUERY` for reads and EventQL, `POST` for writes, and checks streamed errors and the final `end` item. It tests the server directly, not the Rust client.

- Both valid and stale preconditions with no candidates returned `events-missing`. The single query above returned `(0,0)` on an empty store and `(N,0)` with only A populated. Across three runs of 64 races with atomic A+B appends it saw 187 pre-write and 5 post-write pairs, never a mixed pair. The snapshot guarantee, not the number of trials, is what makes this a valid decision point.
- With B current but read-only A at 66 instead of 64, both head and count guards rejected a B+C batch. B stayed at 64 and C stayed absent. The only error detail was `{"precondition":1}`. Advancing A once before a fresh query yielded 67, not 66. With both guards stale, a native check at index 1 failed before an EventQL check at index 0. A follow-up run checked both permutations within each family: index 0 failed first.
- Filtered reads taking one match per page delivered IDs `0,9,10,11` in order, including a B event committed after the first page. The envelope preserved duplicate JSON keys, a wide integer, a scalar and array whitespace. This checks cursor resumption, not process restart or failover. The follow-up also wrote and decoded seven canonical subjects, including case variants, a slash, a NUL, distinct Unicode normalizations and a maximum-length ID (898-character path).

### Guard cost

Local elapsed milliseconds, **median of three run medians**. Each fresh history used one warmup and 12 timed appends per strategy in rotating order. Each A append raced an unconditional B append from a two-thread barrier. Timings include connection setup and response decoding; cold head includes reading and counting the entire stream. A grows by 39 events during a run. No timeouts occurred; stale head and count checks also refused writes at both sizes.

| Initial A events | Guard | A append (ms) | Concurrent B append (ms) |
| ---: | --- | ---: | ---: |
| 1,000 | Known head | 0.565 | 0.494 |
| 1,000 | Cold head | 11.705 | 0.943 |
| 1,000 | EventQL count | 2.643 | 0.519 |
| 20,000 | Known head | 1.038 | 1.026 |
| 20,000 | Cold head | 210.236 | 4.126 |
| 20,000 | EventQL count | 28.242 | 1.397 |

The other writer can arrive before the guard. Its 20,000-event count-case run medians ranged from 1.343 to 14.128 ms; this is not a bound on blocking. These loopback results compare strategies, not production capacity.

## Local model

Run `python3 docs/backend-assessments/eventsourcingdb-model.py` from the repository root without `-O`. The [model](eventsourcingdb-model.py) round-tripped encoded IDs and raw scalar/array/duplicate-key JSON, paged IDs `0,1,9,10` one match at a time across subjects (skipped 1), and checked persistent mismatches over 64 append-only histories. Median of seven `timeit` runs on prebuilt integer lists, µs per operation:

| Subject IDs | Compare last ID | Count by iteration |
| ---: | ---: | ---: |
| 1,000 | 0.019 | 14 |
| 25,000 | 0.020 | 353 |
| 1,000,000 | 0.020 | 14,265 |

These measure local work, **not** EventQL, network or cold head lookup.

## What would change the decision

Resolve conflict precision and demonstrate affordable cold lookup before committing to an adapter. CI would need disposable version-pinned servers and per-fixture event budgets (larger histories need licensed capacity). Require the [backend suite](../../eventcore-testing/src/contract.rs), concurrent empty/stale checks, no partial writes, filtered restart during commits and leadership loss tests. Maintenance includes SDK negotiation, streaming errors, envelope compatibility and projection coordination.
