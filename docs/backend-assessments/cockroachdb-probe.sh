#!/usr/bin/env bash
# Run from the repository root with a path to the approved Linux amd64 binary.
# No exposed ports, host data directories, existing SQL servers or license keys.
set -euo pipefail
: "${1:?pass the path to cockroach v26.4.0}"
container=$(docker run --rm -d --network none --entrypoint sleep docker.io/library/postgres:17 infinity)
trap 'docker rm -f "$container" >/dev/null' EXIT
docker cp "$1" "$container:/tmp/cockroach"
docker cp eventcore-postgres/migrations "$container:/tmp/events"
docker cp eventcore-postgres/projection-migrations "$container:/tmp/projections"
docker exec -i "$container" bash -seu <<'CLUSTER'
export COCKROACH_SKIP_ENABLING_DIAGNOSTIC_REPORTING=true
cd /tmp
join=127.0.0.1:26251,127.0.0.1:26252,127.0.0.1:26253
for n in 1 2 3; do
  ./cockroach start --insecure --listen-addr="127.0.0.1:2625$n" \
    --http-addr="127.0.0.1:808$n" --store="/tmp/node$n" --join="$join" \
    --cache=64MiB --max-sql-memory=128MiB --pid-file="/tmp/pid$n" \
    >"node$n.log" 2>&1 &
done
./cockroach init --insecure --host=127.0.0.1:26251
url() { echo "postgres://root@127.0.0.1:2625$1/defaultdb?sslmode=disable"; }
sql() { local n=$1; shift; psql -XAtq -v ON_ERROR_STOP=1 "$(url "$n")" "$@"; }
for n in 1 2 3; do
  for i in {1..60}; do sql "$n" -c 'SELECT 1' && break; sleep 1; done
  sql "$n" -c 'SELECT version()'
done
./cockroach node status --insecure --host=127.0.0.1:26251
# Audit migrations, expecting unsupported SQL. Never use the resulting partial schema.
files=(); for f in events/*.sql; do files+=(-f "$f"); done
if sql 1 -1 "${files[@]}"; then echo 'Recheck migration compatibility'; exit 1; fi
psql -X "$(url 1)" "${files[@]}" -f projections/0001_delivery_source.sql
sql 1 <<'SQL'
CREATE TABLE heads (id TEXT PRIMARY KEY, v INT NOT NULL);
INSERT INTO heads VALUES ('a',0),('b',0),('z',0);
CREATE TABLE events (pos INT PRIMARY KEY, op TEXT UNIQUE, val TEXT);
CREATE TABLE leader (id INT PRIMARY KEY, epoch INT, cp INT);
INSERT INTO leader VALUES (1,1,0);
CREATE TABLE receipts (op TEXT PRIMARY KEY, batch_size INT, pos INT);
CREATE TABLE bench (k INT PRIMARY KEY, n INT NOT NULL);
INSERT INTO bench SELECT i,0 FROM generate_series(0,8) AS t(i);
SQL
for i in {1..60}; do
  voters=$(sql 1 -c 'SELECT min(array_length(voting_replicas,1)) FROM [SHOW RANGES FROM TABLE heads]')
  [[ $voters == 3 ]] && break
  sleep 1
done
[[ $voters == 3 ]]
# Keep session A alive across calls and read each reply before proceeding.
coproc A { psql -XAtq -v VERBOSITY=verbose "$(url 1)" 2>&1; }
ask() {
  printf '%s;\n\\echo END\n' "$1" >&"${A[1]}"
  local line; reply=''
  while IFS= read -r line <&"${A[0]}"; do
    [[ $line != END ]] || return 0
    echo "$line"
    reply+="$line"
  done
  return 1
}
ask 'SELECT pg_try_advisory_lock(28)'; [[ $reply == t ]]
[[ $(sql 2 -c 'SELECT pg_try_advisory_lock(28)') == t ]]
ask 'BEGIN; SELECT pg_try_advisory_xact_lock(28)'; [[ $reply == t ]]
[[ $(sql 2 -c 'SELECT pg_try_advisory_xact_lock(28)') == f ]]
ask "ROLLBACK; BEGIN; SELECT v FROM heads WHERE id='a'"; [[ $reply == 0 ]]
sql 2 -c "UPDATE heads SET v=v+1 WHERE id='a'"
ask "UPDATE heads SET v=v+1 WHERE id='a'; COMMIT"; [[ $reply == *40001* ]]
ask 'ROLLBACK'
[[ $(sql 2 -c "SELECT id,v FROM heads WHERE id IN ('a','b') ORDER BY id") == $'a|1\nb|0' ]]
[[ -z $(sql 2 -c "INSERT INTO events SELECT 1,'stale','b' WHERE (SELECT v FROM heads WHERE id='a')=0 AND (SELECT v FROM heads WHERE id='b')=0 RETURNING pos") ]]
append() { echo "WITH x AS (UPDATE heads SET v=v+1 WHERE id='z' RETURNING v) INSERT INTO events SELECT v,'$1','first' FROM x RETURNING pos"; }
ask "$(append op1)"; [[ $reply == 1 ]]
ask "BEGIN; $(append op2); ROLLBACK"; [[ $reply == 2 ]]
[[ $(sql 3 -c "SELECT v FROM heads WHERE id='z'") == 1 ]]
sql 3 -c 'UPDATE leader SET cp=1 WHERE epoch=1'
ask "BEGIN; $(append op2)"; [[ $reply == 2 ]]
sql 2 -c "$(append op3)" >third & pending=$!
sleep .25; kill -0 "$pending"; ask 'COMMIT'; wait "$pending"
[[ $(<third) == 3 ]]
resume='SELECT pos FROM events WHERE pos>(SELECT cp FROM leader WHERE id=1) ORDER BY pos'
[[ $(sql 3 -c "$resume") == $'2\n3' ]]
# Compare shared vs disjoint counters before terminating a node.
printf 'BEGIN;\nUPDATE bench SET n=n+1 WHERE k=0;\nCOMMIT;\n' >hot.sql
printf 'BEGIN;\nUPDATE bench SET n=n+1 WHERE k=:client_id+1;\nCOMMIT;\n' >free.sql
for f in free hot hot free free hot; do
  pgbench -n -c 8 -j 4 -t 30 --max-tries=20 -f "$f.sql" "$(url 1)"
done
# Kill only the first gateway in this newly created disposable cluster.
kill -KILL "$(<pid1)"
[[ $(sql 2 -c 'UPDATE leader SET epoch=epoch+1 WHERE epoch=1 RETURNING epoch,cp') == '2|1' ]]
[[ $(sql 2 -c "$resume") == $'2\n3' ]]
[[ $(sql 2 -c 'UPDATE leader SET cp=3 WHERE epoch=2 RETURNING cp') == 3 ]]
[[ -z $(sql 3 -c 'UPDATE leader SET cp=1 WHERE epoch=1 RETURNING cp') ]]
# The harness deliberately ignores a successful COMMIT. The caller retries by receipt.
sql 2 -c "BEGIN; INSERT INTO receipts VALUES ('four',1,4); $(append four); COMMIT" >/dev/null
[[ -z $(sql 3 -c "INSERT INTO receipts VALUES ('four',1,4) ON CONFLICT DO NOTHING RETURNING pos") ]]
[[ $(sql 3 -c "SELECT batch_size,pos FROM receipts WHERE op='four'") == '1|4' ]]
[[ $(sql 3 -c "$resume") == 4 && $(sql 3 -c 'SELECT count(*) FROM events') == 4 ]]
echo 'CockroachDB design probes passed'
CLUSTER
