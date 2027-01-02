"""Run #245 against disposable EventSourcingDB 1.3.0 stores. Python 3.11+, Docker."""

import json
import runpy
import secrets
import subprocess
import time
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from http.client import HTTPConnection
from pathlib import Path
from statistics import median
from threading import Barrier

IMAGE = 'docker.io/thenativeweb/eventsourcingdb:1.3.0'
A, B = '/ec/A', '/ec/B'


def docker(*args):
    return subprocess.check_output(['docker', *args], text=True).strip()


@contextmanager
def server():
    token = secrets.token_hex(16)
    cid = docker('run', '--rm', '-d', '-p', '127.0.0.1::3000', IMAGE, 'run',
                 '--api-token=' + token, '--data-directory-temporary',
                 '--http-enabled', '--https-enabled=false')
    try:
        port = int(docker('port', cid, '3000/tcp').split(':')[-1])
        for _ in range(100):
            conn = HTTPConnection('127.0.0.1', port, timeout=2)
            try:
                conn.request('GET', '/api/v2/system/ping')
                if conn.getresponse().status == 200:
                    break
            except OSError:
                pass
            finally:
                conn.close()
            time.sleep(0.1)
        else:
            raise RuntimeError('server did not start')
        yield Client(port, token)
    finally:
        docker('rm', '-f', cid)


class Client:
    def __init__(self, port, token):
        self.port = port
        self.headers = {'Content-Type': 'application/json', 'Authorization': 'Bearer ' + token}

    def call(self, route, payload, *, error=None):
        conn = HTTPConnection('127.0.0.1', self.port, timeout=15)
        try:
            method = 'POST' if route == 'write-events' else 'QUERY'
            conn.request(method, '/api/v2/data/' + route, json.dumps(payload), self.headers)
            response = conn.getresponse()
            body = response.read()
            assert response.status == 200, (response.status, body[:300])
        finally:
            conn.close()
        try:
            items = [json.loads(line) for line in body.splitlines() if line.strip()]
        except json.JSONDecodeError as exc:
            raise AssertionError(f'invalid {route} response') from exc
        assert items and items.pop()['type'] == 'end', 'truncated response'
        items = [i for i in items if i['type'] != 'heartbeat']
        if error:
            failure, = items
            assert failure['type'] == 'error' and failure['data']['code'].endswith('/' + error), failure
            return failure['data']['details']
        expected = 'row' if route == 'run-eventql-query' else 'event'
        for item in items:
            assert item['type'] == expected, item
        return [item['data'] for item in items]

    def counts(self):
        query = f'FROM e IN events PROJECT INTO {{ a: COUNT(e.subject == "{A}"), b: COUNT(e.subject == "{B}") }}'
        row, = self.call('run-eventql-query', {'query': query})
        return row['value']['a'], row['value']['b']

    def write(self, events, guards=(), *, error=None):
        result = self.call('write-events', {'events': events, 'preconditions': guards}, error=error)
        if not error:
            assert len(result) == len(events)
        return result

    def read(self, subject, **options):
        return self.call('read-events', {'subject': subject, 'options': options})


def event(subject, kind='added', raw='null'):
    return {'type': 'io.eventcore.envelope.v1', 'subject': subject,
            'source': 'https://eventcore.test', 'data': {'event_type': kind, 'event_data': raw}}


def head(subject, identifier):
    return {'type': 'isSubjectOnEventId', 'payload': {'subject': subject, 'eventId': identifier}}


def count(subject, n):
    query = f'FROM e IN events WHERE e.subject == "{subject}" PROJECT INTO COUNT() == {n}'
    return {'type': 'isEventQlQueryTrue', 'payload': {'query': query}}


def race(pool, left, right):
    barrier = Barrier(2, timeout=10)

    def timed(fn):
        barrier.wait()
        start = time.perf_counter()
        result = fn()
        return result, (time.perf_counter() - start) * 1000

    first, second = pool.submit(timed, left), pool.submit(timed, right)
    return first.result(), second.result()


def contracts(db, pool):
    assert db.counts() == (0, 0)
    db.write([], [count(A, 0)], error='events-missing')
    db.write([], [count(A, 1)], error='events-missing')
    observed = Counter()
    for n in range(64):
        (snapshot, _), (pair, _) = race(pool, db.counts, lambda: db.write([event(A), event(B)]))
        assert snapshot in ((n, n), (n + 1, n + 1)), snapshot
        observed[snapshot[0] - n] += 1
        assert [e['id'] for e in pair] == [str(2*n), str(2*n+1)]
    assert db.counts() == (64, 64)
    # A is read-only. Keep B current while A moves twice past our expectation.
    db.write([event(A), event(A)])
    for stale in (head(A, '126'), count(A, 64)):
        details = db.write([event(B), event('/ec/C')], [head(B, '127'), stale],
                           error='precondition-violated')
        assert details == {'precondition': 1}, details
        assert db.counts() == (66, 64) and not db.read('/ec/C')
    print('snapshot before/after:', observed[0], observed[1], 'after refusals:', db.counts())
    # A later read names a real conflict, not necessarily the rejection-time count.
    db.write([event(A)])
    assert db.counts() == (67, 64)
    # Native checks run before EventQL regardless of array position.
    details = db.write([event(B)], [count(A, 64), head(B, '1')], error='precondition-violated')
    assert details == {'precondition': 1} and db.counts() == (67, 64)
    for guards in ([head(A, '126'), head(B, '1')], [count(A, 64), count(B, 1)]):
        for order in (guards, guards[::-1]):
            details = db.write([event(B)], order, error='precondition-violated')
            assert details == {'precondition': 0} and db.counts() == (67, 64)


def encoded_subjects(db):
    codec = runpy.run_path(str(Path(__file__).with_name('eventsourcingdb-model.py')))
    ids = ['A', 'a', 'a/b', 'a\0', 'é', 'e\u0301', '\U0010ffff' * 255]
    written = db.write([event(codec['subject'](name)) for name in ids])
    rows = db.read('/ec', recursive=True, lowerBound={'type': 'inclusive', 'id': written[0]['id']})
    assert [codec['stream_id'](r['subject']) for r in rows] == ids
    print('encoded subjects:', len(rows), 'longest:', max(len(r['subject']) for r in rows))


def resume(db):
    raw = '{"n": 1, "n": 18446744073709551616}'
    db.write([event(A, raw=raw), event(A, 'ignored'), event('/ec/C')] + [event(B, 'ignored')]*6
             + [event(B, raw='42'), event(A, raw='[ true ]')])
    checkpoint, seen = None, []
    while True:
        options = {} if checkpoint is None else {'lowerBound': {'type': 'exclusive', 'id': checkpoint}}
        rows = db.read('/ec', recursive=True, **options)
        match = next((r for r in rows if r['subject'] in (A, B) and r['data']['event_type'] == 'added'), None)
        if match is None:
            break
        checkpoint = match['id']
        seen.append((checkpoint, match['data']['event_data']))
        if len(seen) == 1:
            db.write([event(B)])
    assert seen == [('0', raw), ('9', '42'), ('10', '[ true ]'), ('11', 'null')], seen
    print('filtered restart:', seen)


def benchmark(db, pool, size):
    for _ in range(size // 500):
        db.write([event(A)] * 500)
    assert db.counts() == (size, 0)
    last = str(size - 1)
    n = size
    times = {name: [] for name in ('cached', 'cold', 'count')}
    for trial in range(13):
        order = list(times)
        for mode in order[trial % 3:] + order[:trial % 3]:
            def guarded(mode=mode, n=n, last=last):
                if mode == 'cold':
                    rows = db.read(A)
                    assert len(rows) == n and rows[-1]['id'] == last
                    guard = head(A, rows[-1]['id'])
                elif mode == 'cached':
                    guard = head(A, last)
                else:
                    guard = count(A, n)
                return db.write([event(A)], [guard])[0]['id']

            (new_id, elapsed), (_, peer) = race(pool, guarded, lambda: db.write([event(B)]))
            if trial:
                times[mode].append((elapsed, peer))
            last, n = new_id, n + 1
    assert db.counts() == (size + 39, 39)
    for stale in (head(A, str(size - 1)), count(A, size)):
        details = db.write([event(B)], [stale], error='precondition-violated')
        assert details == {'precondition': 0} and db.counts() == (size + 39, 39)
    for mode, samples in times.items():
        print(size, mode, 'ms (guarded, peer):', *(round(median(col), 3) for col in zip(*samples)))


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('Run without -O: assertions check the results')
    with ThreadPoolExecutor(max_workers=2) as pool:
        with server() as db:
            contracts(db, pool)
        with server() as db:
            resume(db)
            encoded_subjects(db)
        for size in (1000, 20000):
            with server() as db:
                benchmark(db, pool, size)
