# Candidate event stores

These investigations cover **proposed** stores, not supported adapters. To pick a store you can use today, see [Choose a backend](../guide/src/how-to/choose-a-backend.md). A community recommendation means the use case looks promising for a separate project, not that an adapter already exists.

| Investigation | Recommendation | What the evidence shows |
| --- | --- | --- |
| [redb](redb.md) · [#248](https://github.com/jwilger/eventcore/issues/248) | Community adapter | A single writer protected both indexes across rollback and reopen. Avoiding a C build is the benefit; the local comparison did not show a speed advantage over SQLite. |
| [KurrentDB](kurrentdb.md) · [#246](https://github.com/jwilger/eventcore/issues/246) | Defer | The server validator rejects zero records. Checking participants one at a time can accept a state that never existed. |
| [EventSourcingDB](eventsourcingdb.md) · [#245](https://github.com/jwilger/eventcore/issues/245) | Pending server measurements | The local model preserves envelopes and numeric cursor order. It cannot verify empty validation or compare the two precondition strategies on the server. |
| [MySQL and MariaDB](mysql-mariadb.md) · [#244](https://github.com/jwilger/eventcore/issues/244) | Community adapters | Both engines reproduced a missed event with auto-increment positions. Both can serialize position allocation, but session-lock behavior differs. |
| [SQL Server](sql-server.md) · [#249](https://github.com/jwilger/eventcore/issues/249) | Defer | The ordering model needs a shared counter. Driver cancellation, pool reuse and lock behavior still need live tests. |
| [FoundationDB](foundationdb.md) · [#243](https://github.com/jwilger/eventcore/issues/243) | Defer | Versionstamps plus ordinals ordered the model without a shared counter. Native client ownership and recovery need cluster tests. |
| [CockroachDB](cockroachdb.md) · [#250](https://github.com/jwilger/eventcore/issues/250) | Defer | Two sessions acquired the same PostgreSQL-style advisory lock. A separate adapter would need different migrations and leadership. |
| [DynamoDB](dynamodb.md) · [#247](https://github.com/jwilger/eventcore/issues/247) | Defer | The emulator rejected stale plans and recovered the log, but every writer contends on one item. Cost estimates are not AWS measurements. |
| [MongoDB](mongodb.md) · [#251](https://github.com/jwilger/eventcore/issues/251) | Defer | Snapshot reads alone allowed a stale decision to commit. Guard writes prevented it on the test replica set, at the cost of writes even for validation. |

Before implementing an adapter, read the [backend contract](../guide/src/how-to/custom-backend.md). In particular, a transaction must validate every expected version even if it writes nothing. A projector must never advance past a position that a later commit can fill. The experiments here test individual assumptions; none replaces the contract suite, restart tests or a supported-version policy.
