# KurrentDB — #246

**Defer; no supported version.** KurrentDB 26.1 is the first candidate for nonempty writes. It lacks a demonstrated way to validate a whole read set without writing. A Rust client upgrade alone would not solve that [EventCore contract](../guide/src/how-to/custom-backend.md) requirement.

## What the server and Rust client provide

- The [version comparison](https://docs.kurrent.io/clients/node/v1.3/appending-events) and [26.1.0 protocol](https://github.com/kurrent-io/KurrentDB/blob/v26.1.0/proto/kurrentdb/protocol/v2/streams/streams.proto#L37-L57) specify unary `StreamsService.AppendRecords`: send `into_entries()` in order (A, B, A), plus one independent check per `expected_versions()` entry, including unwritten C. All checks precede one atomic commit; failure writes nothing. Single-stream loops can partially commit; 25.1 grouped append couples expectations to writes and doesn't guarantee cross-stream order.
- [Rust `kurrentdb` 1.2.0](https://docs.rs/kurrentdb/1.2.0/kurrentdb/struct.Client.html) exposes `append_to_stream`, `batch_append` and `read_all`, not `AppendRecords`. Neither the published source nor [upstream revision `d76e58b`](https://github.com/kurrent-io/KurrentDB-Client-Rust/tree/d76e58ba464b2dc77c196ffefbca330ce9df938d) had that RPC. Prefer upstream support; otherwise maintain generated tonic/prost V2 bindings, rich error decoding, TLS/auth, leader routing and capability detection. Never split requests exceeding server record/append limits or blindly retry an unknown commit outcome.
- The [registered validator](https://github.com/kurrent-io/KurrentDB/blob/v26.1.0/src/KurrentDB.Plugins.Api.V2/ApiV2Plugin.cs#L40-L45) requires [nonempty records and case-insensitively unique checks](https://github.com/kurrent-io/KurrentDB/blob/v26.1.0/src/KurrentDB.Api.V2/Modules/Streams/Validators/AppendRecordsRequestValidator.cs). Compared locally: identical at [the issue revision](https://github.com/kurrent-io/KurrentDB/blob/f72aef498731402c8b7a07c8082442f9913cf13d/src/KurrentDB.Api.V2/Modules/Streams/Validators/AppendRecordsRequestValidator.cs), v26.1.0 and v26.1.1. The [handler](https://github.com/kurrent-io/KurrentDB/blob/v26.1.0/src/KurrentDB.Api.V2/Modules/Streams/StreamsService.cs#L178-L340) also indexes streams with `OrdinalIgnoreCase`. Never fold IDs or drop a check. Use an owned prefix plus lowercase hex of UTF-8 for **both** records and checks, verify size limits and decode before filtering. This does not transparently adopt existing raw names.

**Zero records:** upstream [CheckOnly tests](https://github.com/kurrent-io/KurrentDB/tree/v26.1.0/src/KurrentDB.Api.V2.Tests/Modules/Streams/AppendRecords/CheckOnly) still write another stream. Checking A then B can accept `(0,1)` across an atomic `(0,0) → (1,1)` change. Skipping validation or writing a marker changes semantics. Seek a server-side validate-only operation returning the same violations, or prove a linearizable committed-prefix read spanning all participants. A double collect of unchanged heads would work with linearizable, monotonic reads; neither independent replica reads nor a possibly lagging indexed log establish that premise.

## Conflicts and replay

Map absence to an empty stream, count 0 to `NoStream` (−1), count n > 0 to revision n−1. [Server tests](https://github.com/kurrent-io/KurrentDB/blob/v26.1.0/src/KurrentDB.Api.V2.Tests/Modules/Streams/AppendRecords/CheckOnly/WhenExpectingRevision.cs) show 11 records satisfy revision 10, first write returns 0, and `FailedPrecondition` carries `AppendConsistencyViolationErrorDetails`. Decode a violated stream, original expected count and actual `NotFound` → 0 or revision r → checked r+1 into `VersionConflict`. [NoStream against three records](https://github.com/kurrent-io/KurrentDB/blob/v26.1.0/src/KurrentDB.Api.V2.Tests/Modules/Streams/AppendRecords/CheckOnly/WhenExpectingNoStream.cs) reports 2. Do not infer conflicts from status alone. Fail closed on deletion/tombstones, invalid details or overflow. Disallow soft/hard deletion, recreation, temporary streams and [max age/count or truncate-before](https://github.com/kurrent-io/KurrentDB/blob/v26.1.0/src/KurrentDB.Core/Data/StreamMetadata.cs) that hide history, even before scavenging.

Read `$all` forward without link resolution. [AllReader](https://github.com/kurrent-io/KurrentDB/blob/v26.1.0/src/KurrentDB.Core/Services/Storage/ReaderIndex/AllReader.cs#L85-L175) compares inclusive `(commit, prepare)` pairs, including `(prepare, prepare)` for self-committed records. [Rust conversion](https://docs.rs/crate/kurrentdb/1.2.0/source/src/event_store/generated.rs) preserves both in the recorded event. Pack commit high and prepare low in a UUID; restart at that pair and discard `<= checkpoint`. Filter decoded streams/types before counting page slots. Commit alone can skip siblings. An earlier prepare committed later sorts later by commit **if** the indexed prefix is complete. The index watermark alone isn't a failover proof: verify no lower pair becomes visible after checkpointing a higher one, including during leader change and mid-batch restart.

**Local evidence, not integration:** a Rust probe against built EventCore types registered `A` and `a` together with zero entries and checked absent/revision conversions and conflicts `(0,3)` and `(11,0)`. A Python page-size-one model resumed among three shared-commit prepares across a filtered row and delivered a later commit. The [reproduction](#reproduce-the-contract-checks) exercises the mappings, not an RPC. No server image or .NET runtime was available; upstream tests were read, not run. Reopening requires approved pinned server/cluster CI, the [shared suite](../../eventcore-testing/src/contract.rs), stale read-only and empty races, restart/failover and competing projector tests. Budget durable per-projector checkpoints and fenced leadership (e.g. in the projection database), plus ongoing protocol compatibility work.

## Reproduce the contract checks

From the repository root, save the Rust block as `probe.rs` in a temporary directory. Build the workspace type library and pass the resulting artifact to `rustc` (replace `$work` with the temporary directory):

```sh
nix develop -c cargo build -p eventcore-types
nix develop -c rustc --edition 2024 -L dependency=target/debug/deps \
  --extern eventcore_types=target/debug/libeventcore_types.rlib "$work/probe.rs" -o "$work/probe"
"$work/probe"
```

```rust
use eventcore_types::{StreamId, StreamVersion, StreamWrites};

fn main() {
    let a = StreamId::try_new("A").unwrap();
    let b = StreamId::try_new("a").unwrap();
    let writes = StreamWrites::new()
        .register_stream(a.clone(), StreamVersion::new(0)).unwrap()
        .register_stream(b.clone(), StreamVersion::new(11)).unwrap();
    assert_eq!(writes.expected_versions().len(), 2);
    let revision = |count: usize| count.checked_sub(1); // None = NoStream
    let count = |rev: Option<usize>| rev.map_or(0, |r| r.checked_add(1).unwrap());
    for (id, reported, conflict) in [(a, Some(2), (0, 3)), (b, None, (11, 0))] {
        let expected = writes.expected_versions()[&id].into_inner();
        assert_eq!((expected, count(reported)), conflict);
        assert_eq!(count(revision(expected)), expected);
    }
    assert_eq!(revision(11), Some(10));
    assert_eq!(revision(0), None);
    assert!(writes.into_entries().is_empty());
}
```

Run this second block with `python3 -`. Each fetch restarts **inclusively** and selects one match, so the test also covers duplicate suppression and a filtered middle record.

```python
from uuid import UUID
rows = [(10, 3, 'A'), (10, 4, 'skip'), (10, 5, 'a'), (11, 2, 'B')]
positions = [(UUID(int=(c << 64) | p), name) for c, p, name in rows]
seen, checkpoint = [], None
while True:
    page = [(k, name) for k, name in positions if checkpoint is None or k >= checkpoint]
    match = next(((k, name) for k, name in page if k != checkpoint and name != 'skip'), None)
    if match is None:
        break
    checkpoint, name = match
    seen.append(name)
assert seen == ['A', 'a', 'B']
```
