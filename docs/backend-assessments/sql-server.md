# SQL Server — [#249](https://github.com/jwilger/eventcore/issues/249)

**Recommendation: defer. No SQL Server version is supported.** A team already operating SQL Server could keep event history, read models and backups in one database without adding PostgreSQL. The January 1, 2027 issue snapshot shows an owner-filed request, no comments, reactions or assignee, and no other SQL Server or MSSQL match in the supplied issue titles and bodies. That is a use case, not evidence of a deployment, a required version or an adapter maintainer. Reconsider a community adapter when a user can name their deployment, throughput requirement and owner for ongoing integration tests.

Start any evaluation with **SQL Server 2022 (16.x), compatibility level 160**, one fully durable, writable primary, disk-based tables, direct session-affine TDS connections and `READ_COMMITTED_SNAPSHOT` (RCSI) **ON**. It has [extended support into 2033](https://learn.microsoft.com/en-us/lifecycle/products/sql-server-2022). Test on Linux x86-64 Developer Edition for development only; qualify the actual production edition and host separately. Don't infer support for older versions, 2025 with optimized locking, Windows integrated authentication, Azure SQL Database/Managed Instance, readable secondaries, failover or session-multiplexing proxies. These add deployment, locking or reconnection cases without identified demand. Requiring RCSI is a database-wide operational constraint, not a setting to change silently on a shared database.

**Evidence boundary:** [backend contract](../guide/src/how-to/custom-backend.md) at `59101a9`, Microsoft documentation, published crate source and a local schedule model. No SQL Server instance, driver build, migration, benchmark, license acceptance or contract-suite run. The following is a proposed protocol, not observed engine behavior.

## Atomic append, including no writes

Use explicit `READ COMMITTED` transactions with RCSI for ordinary reads. Plain reads see a statement snapshot; they don't reserve a version or an absent key. Even a unique event key would not catch a change to a read-only participant. Use [locking table hints](https://learn.microsoft.com/en-us/sql/t-sql/queries/hints-transact-sql-table?view=sql-server-ver16) for validation instead:

1. On one connection, begin and visit **every** registered expectation in a common key order, not just destinations. For each, seek `SELECT version FROM heads WITH (UPDLOCK, HOLDLOCK) WHERE stream_key = @key` on a unique indexed key. Use the same exact byte identity for locking and lookup; don't let default case-insensitive or space-padded string comparisons merge IDs. Define and check index length limits before adopting a physical encoding; never truncate.
2. `UPDLOCK` retains an update lock on an existing key through transaction end. `HOLDLOCK` gives this table serializable semantics: a missing key counts as zero and its insertion range is protected (typically `RangeS-U` on an indexed update scan). An insert into that gap cannot slip between validation and commit. See Microsoft's [key-range conditions and singleton miss](https://learn.microsoft.com/en-us/sql/relational-databases/sql-server-transaction-locking-and-row-versioning-guide?view=sql-server-ver16#serializable-range-scan-singleton-fetch-delete-and-insert). Verify the actual access plan and locks; scans, shared gaps and escalation can block unrelated streams. Don't assume row granularity or deadlock freedom. No unhinted validation, `SNAPSHOT` transaction or alternate writer bypassing this protocol.
3. On the first mismatch roll back and return `VersionConflict { stream_id, expected, actual }` from the locked observation, not a later reread. For example, if B advanced to 4 against expected 3, both an A-only write depending on B and an empty decision must fail with `(B, 3, 4)`. Neither may change A, B, the log or the tail. A current empty append completes only after checking the whole map, without creating absent heads or allocating positions.
4. Otherwise reserve positions as below. Insert immutable events in emission order with unique `(stream_key, version)` and global position keys, preserving type name and raw JSON. Create or update only written heads, incrementing once per event. Check arithmetic and conversions; commit once. All validated keys remain protected together through that decision. Abort on any failure; deadlocks, timeouts, constraint and transport errors are operation-specific `StoreFailure`s with cause, not invented conflicts. A lost commit reply is indeterminate: discard the connection and reconcile durable state before resubmitting, not blind retry.

## Why the cursor is safe

**Counterexample.** A inserts on stream X with position 41 and pauses. B inserts on Y with 42 and commits. An RCSI poll sees 42 but not 41, handles it and saves 42. A commits. `position > 42` can never return 41. [IDENTITY](https://learn.microsoft.com/en-us/sql/t-sql/statements/create-table-transact-sql-identity-property?view=sql-server-ver16) permits concurrent allocations; [SEQUENCE](https://learn.microsoft.com/en-us/sql/t-sql/statements/create-sequence-transact-sql?view=sql-server-ver16) allocates outside the transaction. Gaps from aborts also make waiting for every missing number unsafe for progress. Sorting or disabling caching doesn't fix visibility.

**Commit gate.** Seed exactly one durable tail row at zero per log. After head validation, each nonempty transaction executes `UPDATE log_tail SET last_pos = last_pos + @n OUTPUT deleted.last_pos WHERE id = 1` and requires exactly one result. Use the old value `t` internally for `t+1 … t+n`; never publish `OUTPUT` as a commit acknowledgement. The conflicting update on that same row waits for transaction end, including for disjoint streams. A writer delayed *before* the update can commit later but then gets higher positions. One delayed *after* it prevents any successor allocating until it commits or rolls back. Rollback restores `t` and publishes nothing; commit exposes the whole extension and new tail together. Induction from zero gives a committed prefix at every statement snapshot. This serializes the final portion of all appends; measure contention before promising throughput.

Read a committed high-water mark `H` from that row on the primary. Page immutable rows in numeric order over `(checkpoint, H]`, never `NOLOCK` or `READPAST`. Subsequent statement snapshots on the same history cannot lose those rows, and future commits start above `H`. Encode positive checked `bigint` positions monotonically as zero-extended `Uuid::from_u128` for `StreamPosition`; compare numbers in SQL, not `uniqueidentifier` sort order. Apply exact EventCore filters before counting page slots, fetching more bounded candidates as needed. Surface selected decode failures at their positions. Checkpoint only handled or explicitly skipped rows under unchanged selection. Thus resumption cannot miss a late predecessor. After restoring an older history, invalidate incompatible checkpoints and rebuild affected models.

### Reproduce the ordering check

Python 3.14.8, standard library. Lowercase allocates one position, uppercase finishes that writer, `P` drains visible rows and checkpoints their maximum. Enumerate both commit/abort outcomes independently. The gate excludes overlapping allocation-to-finish intervals, not overlapping command execution. This checks the implication of exclusion, **not** whether SQL Server or a particular driver enforces it.

```python
from itertools import permutations, product
for gated in (False, True):
    runs = misses = 0
    for s in permutations('aAbBP'):
        if any(s.index(w) > s.index(w.upper()) for w in 'ab'):
            continue
        if gated and not (s.index('A') < s.index('b') or s.index('B') < s.index('a')):
            continue
        for ok in product((False, True), repeat=2):
            runs += 1
            rows, pos, tail = [], {}, 0
            for step in s:
                if step == 'P':
                    cp = max(rows, default=0)
                elif step.islower():
                    pos[step.upper()] = tail + 1
                    if not gated:
                        tail += 1
                elif ok['AB'.index(step)]:
                    rows.append(pos[step])
                    if gated:
                        tail += 1
                    if s.index(step) > s.index('P') and pos[step] <= cp:
                        misses += 1
    print(gated, runs, misses)
```

Observed `(gated, schedules, missed late commits)`: `False 120 2`, `True 40 0`. The two failures are `abBPA` and `baAPB` with both committing.

## Rust client and operations

Source inspection of versioned crates, not a claim of interoperability:

- **First candidate:** [Tiberius 0.13.0](https://docs.rs/crate/tiberius/0.13.0/source/src/client.rs) has `begin_transaction_with_isolation`, commit and rollback using the connection's transaction descriptor, parameterized queries and a borrowing `QueryStream`. Capture the stream head at open and fetch bounded version pages through that fixed end, draining responses and releasing ordinary connections before yielding owned data. Decode command history without type filtering. Dropping a future does not cancel server work. After ending the borrow, `cancel_query` sends Attention and drains its acknowledgement; that isn't rollback. Explicitly roll back and verify clean session state or discard the socket, including on task cancellation.
- [bb8-tiberius 0.17.0](https://docs.rs/crate/bb8-tiberius/0.17.0/source/src/lib.rs) targets 0.13, but `is_valid` issues `SELECT 1` and `has_broken` returns false. Neither establishes transaction cleanup or lock ownership. Require discard-on-uncertainty before pooling; reserve capacity for reads independently of leaders. [refinery-core 0.10.0](https://docs.rs/crate/refinery-core/0.10.0/source/src/drivers/tiberius.rs) has a Tiberius migration path using explicit SQL transactions and dropping query results. Test late batch errors and rollback of both schema and ledger before relying on it. Prefer serialized, versioned T-SQL migrations on a dedicated connection with fully consumed results and separate DDL permissions.
- [mssql-client 0.20.2](https://docs.rs/crate/mssql-client/0.20.2/source/src/client.rs) offers consuming transaction state transitions, `query_stream` rather than buffered `query`, and [stream cancellation](https://docs.rs/crate/mssql-client/0.20.2/source/src/row_stream.rs). No compatible migration or pool reset path was verified here. The workspace's PostgreSQL approach isn't a driver switch: [SQLx 0.9.1](https://docs.rs/crate/sqlx/0.9.1/source/README.md) records MSSQL removal in 0.7.

## Leadership and transaction boundaries

Use one **dedicated, unpooled physical session** per guard. Request [sp_getapplock](https://learn.microsoft.com/en-us/sql/relational-databases/system-stored-procedures/sp-getapplock-transact-sql?view=sql-server-ver16) once with `Exclusive`, `Session`, timeout 0. Use a common database, principal and stable namespaced resource per projector; avoid silent `nvarchar(255)` truncation, e.g. with a fixed-length digest of the full identity. Accept 0/1; classify only timeout −1 on this no-wait request as contention, not cancellation, deadlock or call failure. Transaction ownership would release between polls; repeated acquisition on one session is counted, so a recycled owner can appear to win twice.

Check [APPLOCK_MODE](https://learn.microsoft.com/en-us/sql/t-sql/functions/applock-mode-transact-sql?view=sql-server-ver16) for `Exclusive` on that same session in `check_leadership` and before guarded checkpoint writes. Implement `save_checkpoint_on_session` there, including retries; never fall back to a pool write on failure. Fail closed on uncertain ownership or disconnect; no transparent reconnect. Release explicitly with matching `sp_releaseapplock` and close. Drop must discard the transport even without an async runtime. Server logout or shutdown releases session locks, but network loss can delay detection. A successor must acquire afresh and reload durable progress.

Ordinary `run_projection` applies and saves separately. Leadership cannot undo external effects already in flight; a crash between apply and save permits redelivery. **Same-database atomic effects are possible, but require a separate transactional runner**: on the owning session begin a local transaction, verify ownership and expected progress for the source/projector/selection, apply SQL model changes and advance progress together, then commit. Roll back both on failure; after ambiguous commit reacquire and inspect progress before repeating. This requires a transaction-aware handler, not merely the four ordinary traits. External calls still need idempotence or an outbox. See [ADR-0051](../adr/ADR-0051-lossless-global-projection-delivery.md).

## Gates before adoption

Budget a [licensed SQL Server CI job](https://learn.microsoft.com/en-us/sql/linux/quickstart-install-connect-docker?view=sql-server-ver16) with explicit operator approval of the EULA, pinned image/CU, x86-64 runner, memory and startup time, isolated databases, TLS configuration and lifecycle cleanup. Maintain driver, pool, migration and server patch compatibility; repeat the matrix for each additional version or deployment claimed. No such job was provisioned.

Require `eventcore_testing::backend_contract_tests!` plus independent-session tests: hold existing and missing heads while a competitor updates or inserts, race stale read-only and empty decisions, inject mid-batch failure, reproduce the unsafe schedule and verify blocking, rollback and multi-page restart with the gate. Interrupt queries, migrations and commit replies; check pool reuse for leaked transactions. Kill the leader during apply and save, test cancellation, takeover and stale-save rejection. Test both rollback directions and ambiguous-commit recovery separately for any transactional runner. Until these pass and someone owns the cost, the model is not enough to ship an adapter.
