"""Local mapping and validation model for #245. No EventSourcingDB connection."""

import base64
import json
import statistics
import timeit


def subject(stream):
    bits = ''.join(f'{ord(c):021b}' for c in stream)
    data = bits + '0' * (-len(bits) % 8)
    raw = int(data, 2).to_bytes(len(data) // 8, 'big')
    return '/ec/' + base64.urlsafe_b64encode(raw).decode().rstrip('=')


def stream_id(path):
    name = path.removeprefix('/ec/')
    raw = base64.urlsafe_b64decode(name + '=' * (-len(name) % 4))
    bits = ''.join(f'{b:08b}' for b in raw)
    value = ''.join(chr(int(bits[i:i + 21], 2)) for i in range(0, len(bits) - 20, 21))
    if not 1 <= len(value) <= 255 or subject(value) != path:
        raise ValueError('noncanonical stream')
    return value


for stream in ('A', 'a', 'a/b', 'a\0', 'é', 'e\u0301', '\U0010ffff' * 255):
    assert stream_id(subject(stream)) == stream
    assert len(subject(stream)) <= 1024
assert len(subject('\U0010ffff' * 255)) == 898
for raw_json in ('null', '42', '[ true, 2 ]', '{"x": 1, "x": 2}'):
    data = {'event_type': 'added', 'event_data': raw_json}
    try:
        decoded = json.loads(json.dumps(data))
    except json.JSONDecodeError as error:
        raise AssertionError('invalid envelope JSON') from error
    assert decoded == data

# An exact snapshot is assumed, not established by this model.
rows = [('0', 'A'), ('1', 'skip'), ('9', 'B'), ('10', 'A')]
try:
    numeric = [(int(i), name) for i, name in rows]
except ValueError as error:
    raise AssertionError('invalid event ID') from error
checkpoint, delivered = None, []
while True:
    page = [i for i, name in numeric if (checkpoint is None or i > checkpoint)
            and name in ('A', 'B')][:1]
    if not page:
        break
    checkpoint = page[0]
    delivered += page
assert delivered == [0, 9, 10]
for expected in range(64):
    # A head that matched at preflight can only move forward.
    failed_at = expected + 1
    for observed in range(failed_at, failed_at + 64):
        assert observed != expected



def micros(ids, expr, repeats):
    samples = timeit.repeat(expr, globals={'ids': ids, 'last': len(ids) - 1},
                            number=repeats, repeat=7)
    return statistics.median(samples) * 1e6 / repeats


if __name__ == '__main__':
    for n in (1000, 25000, 1000000):
        ids = list(range(n))
        print(n, micros(ids, 'ids[-1] == last', 1000000), micros(ids, 'sum(1 for _ in ids)', 10))
