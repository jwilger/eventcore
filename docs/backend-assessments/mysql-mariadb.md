# MySQL and MariaDB — [#244](https://github.com/jwilger/eventcore/issues/244)

**Recommendation: community adapter for each, not first-party support. Supported versions: none.** Teams already operating InnoDB could reuse their database. Both servers demonstrated the primitives needed for one shared append protocol, but it serializes even unrelated commits and requires a dedicated session per active projector. Share the protocol and test cases, not a compatibility claim: even the identity of a named lock differed between servers. Neither a Rust adapter nor a pass of the [backend contract](../guide/src/how-to/custom-backend.md) is implied.

## Independent runs

Three concurrent local socket clients per fresh official image. These are `VERSION()`, `@@innodb_autoinc_lock_mode`, `@@collation_server` and inspected image digests, not version ranges.

| Image | Server | Mode | Collation | SHA-256 |
| --- | --- | ---: | --- | --- |
| `docker.io/library/mysql:8.4` | `8.4.13` | 2 | `utf8mb4_0900_ai_ci` | `40cbe63f35f4ebcf8261d4bf3eceabce8a7d0043fef38b36315206a0c91a60ea` |
| `docker.io/library/mariadb:11.4` | `11.4.14-MariaDB-ubu2404` | 1 | `utf8mb4_uca1400_ai_ci` | `a106fece95d9c406df814614fb6c7922df0687a04b38810c794223e12758eca0` |

To reproduce, run once per image (replace the tag with `@sha256:<digest>` to pin). Use the matching CLI, `mysql` or `mariadb`. These empty-password settings are only for this isolated throwaway instance.

```sh
image=docker.io/library/mysql:8.4; cli=mysql
# Second run: image=docker.io/library/mariadb:11.4; cli=mariadb
id=$(docker run -d --rm --network none --tmpfs /var/lib/mysql:rw \
  -e MYSQL_ALLOW_EMPTY_PASSWORD=yes "$image")
# After final startup, open A, B and C independently using the same id:
docker exec -it "$id" "$cli" -uroot --skip-reconnect
# After the schedules below, from the launching shell:
docker rm -f "$id"
```

Create `probe244` once; `USE probe244` and `SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED` in each session. Leave autocommit on outside explicit transactions. Run this setup once:

```sql
CREATE TABLE h(k VARBINARY(32) PRIMARY KEY,v INT) ENGINE=InnoDB;
CREATE TABLE e(p INT PRIMARY KEY,k VARBINARY(32),v INT,UNIQUE(k,v)) ENGINE=InnoDB;
CREATE TABLE t(id INT PRIMARY KEY,n INT) ENGINE=InnoDB;
INSERT t VALUES(1,0);
CREATE TABLE cp(n INT) ENGINE=InnoDB;
INSERT cp VALUES(0);
CREATE TABLE bad(i INT AUTO_INCREMENT PRIMARY KEY) ENGINE=InnoDB;
```

Below, leave blocked statements running while switching clients. C sampled `information_schema.processlist` by the waiting client's `CONNECTION_ID()` after 150 ms to confirm the indicated statement was still executing. Results were the same on both servers except where noted. These are controlled SQL schedules, not a stress test. The small keys, integers and single checkpoint are fixtures, not production limits.

## Why the cursor needs a lock

**Negative control.** A: `BEGIN; INSERT bad VALUES(NULL); SELECT LAST_INSERT_ID()` → 1, leave open. B: same → 2, commit. C: `SELECT * FROM bad` → only 2; `UPDATE cp SET n=2`. Commit A. C now sees both rows, but `SELECT COUNT(*) FROM bad WHERE i>(SELECT n FROM cp)` → **0**. Reset `cp.n` to 0. Neither tested auto-increment mode makes allocation order safe for resumption.

**Proposed protocol.** In one explicit InnoDB transaction, sort all distinct expected stream IDs by bytes, not emission order. For each, issue these two point operations (example `a`), not a bulk query whose access order depends on the plan:

```sql
INSERT h VALUES('a',0) ON DUPLICATE KEY UPDATE v=v;
SELECT v FROM h WHERE k='a' FOR UPDATE;
```

The upsert gives even a missing stream a row to lock. Compare the locked versions with **every** expectation, including read-only participants. On mismatch, roll back and return `VersionConflict` with the offending ID, expected and locked actual. With zero events, still validate, then roll back even on success to discard provisional heads. A zero head left by a successful nonempty append means empty. See locking reads in [MySQL](https://dev.mysql.com/doc/refman/8.4/en/innodb-locking-reads.html) and [MariaDB](https://mariadb.com/docs/server/reference/sql-statements/data-manipulation/selecting-data/for-update).

Only after validation, lock the single tail with `SELECT n FROM t WHERE id=1 FOR UPDATE`. For each entry in emission order, advance its stream version and the tail by one; insert `(position,stream,version)` plus the event type and raw JSON bytes. Persist the updated heads and tail and commit once. Use checked counters, e.g. unsigned 64-bit positions zero-extended into `Uuid::from_u128` for `StreamPosition`. Never publish speculative positions.

**Why this works:** starting at committed tail `n`, only its lock holder can extend the log. A rollback exposes neither its range nor a changed tail. A commit publishes the entire range and tail together before the next allocator can proceed. Inductively, every visible position has all predecessors committed. On one primary with immutable history, fresh committed reads ordered by `p` strictly above a handled or explicitly skipped checkpoint cannot miss a late lower position. This assumes all writers follow the protocol; it does not cover lagging replicas, divergent restores or exactly-once external effects. The tail lock is a throughput bottleneck; keep work under it short.

## Replaying the races

Use the head pair above for each key inside `BEGIN`. The schedules manually chose commit or rollback from the observed versions; they did not execute Rust error mapping. The first two fixtures used direct tail updates; the third explicitly contested the allocator.

1. **Missing heads.** A took `a,b` (both 0). B began the same sorted pair expecting `(0,0)` and stalled inserting `a`. A set `a` and tail to 1, inserted `(1,'a',1)` and committed. B obtained `(1,0)`: conflict on `a`, expected 0, actual 1. Roll back B.
2. **Read-only dependency.** A locked `a`, advanced it and the tail to 2, inserted `(2,'a',2)` and held the transaction. B intended to write only stream `0`, expecting `0:0,a:1`. It created head `0` then blocked on `a`. Commit A. B read 2, not 1, for `a`; roll back B. Repeat B's two head reads twice without events, once assuming stale `a:1`, once current `a:2`. Both returned `(0,2)`, so reject the first and accept the second after rollback. C saw only heads `a:2,b:0` and events 1 and 2; no placeholder `0` survived.
3. **Resume.** C saved `UPDATE cp SET n=2`. A locked `a`, locked tail 2, staged `(3,'a',3)` and advanced head and tail to 3. B locked `b` but stalled on the tail. C's `SELECT * FROM e WHERE p>(SELECT n FROM cp)` was empty. Commit A; B read tail 3, inserted `(4,'b',1)`, set `b:1` and tail 4 and committed. C repeated the query with `ORDER BY p` and got **3 then 4**. Separately, staging tail 6, incrementing both heads and inserting `(5,'b',2),(6,'a',4)` then rolling back left exactly events 1–4, heads `(3,1)` and tail 4.
4. **Deadlock control.** A locked `a`, B locked `b`. A upserted `b` and stalled; B upserted `a`. B got `1213 (40001)` and A proceeded. Roll back both. Sorting removes this inversion, not every possible deadlock. Abort the whole attempt on errors, including lock timeouts. Only retry a known abort with fresh validation; never infer a version conflict from an SQL error. Preserve operation and cause as `StoreFailure` for other failures, especially an unknown commit outcome; reconcile before replaying.

## Leadership, matching and immutability

- **Simulated pool reuse.** A ran `BEGIN; SELECT GET_LOCK('ec',0); ROLLBACK`, reacquired on the same connection and called `RELEASE_LOCK('ec')` once. All three functions returned 1. B's `GET_LOCK('ec',0)` still returned 0. B's `GET_LOCK('EC',0)` returned **0 on MySQL, 1 on MariaDB**. C interrupted A's `SELECT SLEEP(30)` with `KILL QUERY <A-id>` (MySQL returned 1 from sleep; MariaDB reported 1317). B still got 0 for `ec`. After `KILL CONNECTION <A-id>`, B got 1. Statement cancellation is not session cleanup. See [MySQL locking functions](https://dev.mysql.com/doc/refman/8.4/en/locking-functions.html) and [MariaDB GET_LOCK](https://mariadb.com/docs/server/reference/sql-functions/secondary-functions/miscellaneous-functions/get_lock).
- Reserve a non-reconnecting physical session **before** acquisition. Use a stable lowercase hex digest of a length-delimited store namespace and exact projector name within MySQL's 64-character limit. Only 0 means contention; NULL or errors are failures. Verify ownership with `IS_USED_LOCK` against `CONNECTION_ID()` and perform guarded checkpoint replacements on that same session, including retries and backward rebuild saves. Stop on loss; never fall back to a pool save. Close on cancellation or uncertain release, including cancellation during acquisition. Budget a connection per leader plus read/write capacity. This is single-server coordination, not failover fencing. No actual async driver, pool reset or lost-response test was run.
- **Matching.** `SELECT 'A'='a',_binary'A'=_binary'a'` yielded `(1,0)`. Inserting `A`, `a_%`, `axx` alongside `a` succeeded in `h`; `WHERE LEFT(k,3)=_binary'a_%'` selected only `a_%`. Bind bytes and use the prefix byte length, not unescaped `LIKE`. Preserve full IDs without truncation. Apply `StreamPattern::matches` and routing-name membership before the page limit, scanning further as needed. Rust glob parity and large-key indexing remain untested.
- **Append-only.** On `e`, create `CREATE TRIGGER noupdate BEFORE UPDATE ON e FOR EACH ROW SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT='immutable'` and its `DELETE` counterpart. Updating version 1 at position 1 to 99, deleting that row, `REPLACE e VALUES(1,'x',99)` and `INSERT e VALUES(1,'x',99) ON DUPLICATE KEY UPDATE v=99` each failed with 1644; all four original rows remained. **Privileged `TRUNCATE TABLE e` succeeded**, leaving zero. Separate migration ownership; allow only SELECT/INSERT on events, no DROP, ALTER, trigger administration or cascading mutations. Restrict mutable tables separately and trust only protocol writers. Verify denial as the runtime principal before shipping; this probe used the container administrator. See [MySQL TRUNCATE](https://dev.mysql.com/doc/refman/8.4/en/truncate-table.html) and [MariaDB TRUNCATE](https://mariadb.com/docs/server/reference/sql-statements/table-statements/truncate-table).

## Cost and support gate

Start with at least two independent service jobs per change, one per candidate build; testing both minimum and latest patches means up to four jobs per pair of release lines. Maintain separate migration/upgrade fixtures, driver compatibility and error mapping, grants, lock behavior and recovery instructions. Run `eventcore_testing::backend_contract_tests!` on each target plus repeated overlapping races, real pool cancellation and takeover during saves, crash/restart with durable storage and checkpoint resume, and tail contention benchmarks. The temporary data directories tested visibility, not durability. Until a maintainer can own those jobs and demonstrate recovery and acceptable contention on each engine, defer first-party inclusion and advertise neither release line as supported.
