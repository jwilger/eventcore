# eventcore-demo

`eventcore-demo` is a small bank that runs on
[EventCore](../README.md) and PostgreSQL. It exists to be read and run: it
shows commands, a transfer that writes to two streams atomically, and a
projection that builds a read model, all through the stable API an
application would use. The crate is not published, and nothing depends on it.

The guide's
[tutorial](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/tutorial/01-first-command.md)
teaches the same ideas step by step with a different domain, a lending
library. Read the tutorial to learn EventCore, and this crate to see a
complete program in one place.

## Run it

The demo needs a PostgreSQL server. The `docker-compose.yml` at the
repository root starts one on port 5433, with the user, password and database
all named `postgres`.

```sh
# From the repository root
docker-compose up -d
cargo run -p eventcore-demo
```

To use another database, set `DATABASE_URL`:

```sh
DATABASE_URL="postgres://user:password@host:5432/dbname" cargo run -p eventcore-demo
```

The program creates EventCore's schema with `PostgresEventStore::try_migrate()`,
which is idempotent, and then runs a fixed script:

1. It opens an account for Alice and one for Bob, each in a stream of its own.
2. It deposits 1000 cents into Alice's account and 250 into Bob's.
3. It transfers 300 cents from Alice to Bob with one command.
4. It runs a projection over the stored events to build a
   `TransactionHistory` read model.
5. It prints each balance and the transaction log from that read model.

Use a dedicated database and run one demo at a time. Every run opens two
new accounts and reports the whole bank history in delivery order. Starting
with an empty store, the first run reports two accounts and 1,250 cents.
The second reports four accounts, twelve log entries and 2,500 cents.

The connection message shows the host, port and database. It omits the user,
password and URL query string. Use a `postgres://` or `postgresql://` URL.
Percent-encode reserved characters in credentials and any `@` in the database
name. On a connection failure, check `DATABASE_URL` and the server logs; the
demo does not echo the server's authentication error.

## What it shows

### Commands

Each command is a struct that derives `Command`, marks its streams with
`#[stream]`, and implements `CommandLogic`. The program runs them with
`eventcore::execute`.

| Command       | Streams                             | Records                                                                | Refused when                                                                    |
| ------------- | ----------------------------------- | ---------------------------------------------------------------------- | ------------------------------------------------------------------------------- |
| `OpenAccount` | the account                         | `AccountOpened`                                                        | the account is already open                                                     |
| `Deposit`     | the account                         | `MoneyDeposited`                                                       | the account is not open                                                         |
| `Withdraw`    | the account                         | `MoneyWithdrawn`                                                       | the account is not open, or the balance is too low                              |
| `Transfer`    | the source and destination accounts | `MoneyWithdrawn` in the source and `MoneyDeposited` in the destination | both are the same account, either is not open, or the source balance is too low |

`Transfer` is the command to read first. It declares both account streams, so
EventCore reads both histories, checks the balance, and stores the two events
together or not at all. If another command changes either account in the
meantime, nothing is stored and the transfer runs again against the new
history.

### A projection

`TransactionHistoryProjector` implements `eventcore::Projector` and folds
events into `TransactionHistory`, which holds a balance for each account and
an ordered log of transactions. `eventcore::run_projection` drives it. The
read model is computed separately from the state each command folds for its
own decision, so the two can change independently.

The history lives only in memory, but PostgreSQL retains the checkpoint.
`ProjectionConfig::from_beginning()` ignores that checkpoint on each start
and saves progress as usual during replay. Resuming instead would leave
older accounts out of the new, empty history.

The demo uses the legacy runner, deprecated on PostgreSQL. It emits a
tracing warning, which the demo does not display. Its UUID cursor can miss
events if writes overlap or clocks differ. For a
production PostgreSQL read model, use the [transactional runner](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/how-to/postgres-transactional-projections.md).

### Domain types

| Concept        | Type                  | Notes                                                      |
| -------------- | --------------------- | ---------------------------------------------------------- |
| Account        | `eventcore::StreamId` | One stream for each account, created by `new_account_id()` |
| Money          | `MoneyAmount`         | Whole cents, always greater than zero                      |
| Account holder | `AccountHolder`       | A trimmed, non-empty name                                  |
| Events         | `BankEvent`           | `AccountOpened`, `MoneyDeposited`, `MoneyWithdrawn`        |

## Tests

The integration tests use only the public API and read as usage examples.

```sh
# Against the in-memory store; needs no services
cargo test -p eventcore-demo --test bank_account_test

# Against PostgreSQL; needs the server from docker-compose
cargo test -p eventcore-demo --test postgres_e2e_test
```

`tests/bank_account_test.rs` covers opening, depositing and withdrawing, the
refusals for a low balance and an unopened account, and the transfer. Its two
transfer tests show the atomic write: after a successful transfer both
balances have changed, and after a refused one neither has.
`tests/postgres_e2e_test.rs` runs the same flow against PostgreSQL and
checks the CLI report across two runs in an isolated schema.

## Code layout

| File                 | Contents                                                       |
| -------------------- | -------------------------------------------------------------- |
| `src/domain.rs`      | `MoneyAmount`, `AccountHolder` and the `BankEvent` enum        |
| `src/commands.rs`    | The four commands, the state each folds, and their error types |
| `src/projections.rs` | The `TransactionHistory` read model and its projector          |
| `src/lib.rs`         | Re-exports of the above                                        |
| `src/main.rs`        | The scripted run against `PostgresEventStore`                  |
| `tests/`             | Integration tests on the in-memory store and on PostgreSQL     |

## Further reading

- [One decision, two streams](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/tutorial/03-multi-stream.md)
  explains the multi-stream write that `Transfer` relies on.
- [Run on PostgreSQL](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/how-to/postgres.md)
  covers the backend this demo uses.
- [`eventcore-examples/tests/experimental_modeling_test.rs`](../eventcore-examples/tests/experimental_modeling_test.rs)
  models a bank transfer with the experimental modeling layer, for comparison
  with the stable API used here.
- [`docs/adr/`](../docs/adr/) records the design decisions.
