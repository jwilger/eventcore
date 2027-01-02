# /// script
# dependencies = ["moto[dynamodb]==5.2.7", "boto3==1.45.11"]
# ///
"""Standalone #247 experiment. Run as a separate process; see dynamodb.md."""

import os
import sys
from collections import Counter
from time import perf_counter


def offline(event, args):
    if event in ('socket.connect', 'socket.getaddrinfo', 'socket.sendto'):
        raise RuntimeError('network disabled')


if not __debug__:
    raise RuntimeError('assertions required')
sys.addaudithook(offline)
os.environ.clear()
os.environ.update(HOME='/nonexistent', AWS_CONFIG_FILE=os.devnull,
                  AWS_SHARED_CREDENTIALS_FILE=os.devnull, AWS_EC2_METADATA_DISABLED='true')

# Standalone uv dependencies, not installed in the workspace interpreter.
import boto3  # pyright: ignore[reportMissingImports]
from moto import mock_aws  # pyright: ignore[reportMissingImports]


TABLE = 'eventcore'


def key(name):
    return {'pk': {'S': name}}


def number(n):
    return {'N': str(n)}


def guard(name, old, increment):
    fields = dict(TableName=TABLE, Key=key(name), ReturnValuesOnConditionCheckFailure='ALL_OLD')
    values = {}
    if old or name == 'frontier':
        fields['ConditionExpression'] = 'v = :old'
        values[':old'] = number(old)
    else:
        fields['ConditionExpression'] = 'attribute_not_exists(pk)'
    if increment:
        fields['UpdateExpression'] = 'SET v = :new'
        values[':new'] = number(old + increment)
    if values:
        fields['ExpressionAttributeValues'] = values
    return {'Update' if increment else 'ConditionCheck': fields}


def put(name, **attributes):
    return {'Put': dict(TableName=TABLE, Item=key(name) | attributes,
                        ConditionExpression='attribute_not_exists(pk)')}


def plan(expected, events='', frontier=None):
    actions = [guard('head:' + s, v, events.count(s)) for s, v in expected.items()]
    if events:
        assert frontier is not None
        actions.append(guard('frontier', frontier, len(events)))
        versions = expected.copy()
        for i, s in enumerate(events, 1):
            versions[s] += 1
            target = f'event:{s}:{versions[s]}'
            actions.append(put(target, kind={'S': 'test'}, payload={'S': '{}'}))
            actions.append(put(f'pos:{frontier+i}', target={'S': target}))
    return actions


def get(db, name):
    return db.get_item(TableName=TABLE, Key=key(name), ConsistentRead=True)['Item']


def version(db, name='frontier'):
    return int(get(db, name)['v']['N'])


def drain(db, after, limit):
    result = []
    for p in range(after + 1, min(version(db), after + limit) + 1):
        target = get(db, f'pos:{p}')['target']['S']
        result.append(get(db, target)['pk']['S'])
    return result


def submit(db, actions):
    return db.transact_write_items(TransactItems=actions, ReturnConsumedCapacity='TOTAL')


def snapshot(db):
    response = db.scan(TableName=TABLE, ConsistentRead=True)
    assert 'LastEvaluatedKey' not in response
    return {item['pk']['S']: item for item in response['Items']}


def cancelled(db, actions, failures):
    before = snapshot(db)
    try:
        submit(db, actions)
    except db.exceptions.TransactionCanceledException as error:
        reasons = error.response['CancellationReasons']
    else:
        raise AssertionError('expected cancellation')
    print([(r['Code'], r.get('Item')) for r in reasons])
    assert len(reasons) == len(actions)
    for i, reason in enumerate(reasons):
        assert reason['Code'] == ('ConditionalCheckFailed' if i in failures else 'None')
        assert reason.get('Item') == failures.get(i)
    assert snapshot(db) == before


@mock_aws
def run():
    session = boto3.Session(aws_access_key_id='dummy', aws_secret_access_key='dummy',
                            region_name='us-east-1')
    db = session.client('dynamodb')
    db.create_table(TableName=TABLE, BillingMode='PAY_PER_REQUEST',
                    KeySchema=[dict(AttributeName='pk', KeyType='HASH')],
                    AttributeDefinitions=[dict(AttributeName='pk', AttributeType='S')])
    db.put_item(TableName=TABLE, Item=key('frontier') | {'v': number(0)})
    delayed = plan({'a': 0, 'c': 0}, 'aca', version(db))
    submit(db, plan({'b': 0}, 'bb', version(db)))
    before = snapshot(db)
    submit(db, plan({'a': 0, 'b': 2}))
    assert snapshot(db) == before
    stale = {'a': 0, 'b': 0}
    b = key('head:b') | {'v': number(2)}
    cancelled(db, plan(stale), {1: b})
    cancelled(db, plan(stale, 'a', version(db)), {1: b})
    cancelled(db, plan(stale, 'b', version(db)), {1: b, 3: None})

    assert drain(db, 0, 1) == ['event:b:1']
    db.put_item(TableName=TABLE, Item=key('checkpoint') | {'v': number(1)})
    cancelled(db, delayed, {2: key('frontier') | {'v': number(2)}, 4: None, 6: None})
    submit(db, plan({'a': 0, 'c': 0}, 'aca', version(db)))
    reader = session.client('dynamodb')
    tail = drain(reader, version(reader, 'checkpoint'), 10)
    assert tail == ['event:b:2', 'event:a:1', 'event:c:1', 'event:a:2']
    print('resumed:', tail)

    # Count actual SDK calls and serialized request bodies, excluding setup.
    calls = Counter()
    bodies = []

    def record(request, event_name, **kwargs):
        operation = event_name.split('.')[-1]
        calls[operation] += 1
        if operation == 'TransactWriteItems':
            bodies.append(len(request.body))

    db.meta.events.register('before-send.dynamodb.*', record)
    capacities = []
    start = perf_counter()
    for i in range(20):
        response = submit(db, plan({'x': 4*i}, 'xxxx', version(db)))
        capacities.append(response.get('ConsumedCapacity'))
    mid = perf_counter()
    assert drain(db, 5, 80) == [f'event:x:{i}' for i in range(1, 81)]
    end = perf_counter()
    assert calls == {'GetItem': 181, 'TransactWriteItems': 20}
    print(calls, 'transaction bytes:', min(bodies), max(bodies),
          'capacity responses:', Counter(map(str, capacities)),
          'append/drain ms:', round(1000*(mid-start), 1), round(1000*(end-mid), 1))

    # Force eight independent streams to plan before any writer submits.
    calls.clear()
    streams = 'ijklmnop'
    plans = [plan({s: 0}, s, version(db)) for s in streams]
    submit(db, plans[0])
    for actions in plans[1:]:
        cancelled(db, actions, {1: key('frontier') | {'v': number(86)}, 3: None})
    for s in streams[1:]:
        submit(db, plan({s: 0}, s, version(db)))
    assert calls['TransactWriteItems'] == 15 and calls['GetItem'] == 15
    print('forced collision:', calls)
    assert drain(reader, 85, 8) == [f'event:{s}:1' for s in streams]


if __name__ == '__main__':
    run()
