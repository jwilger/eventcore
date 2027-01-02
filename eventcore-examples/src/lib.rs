//! The compiled and tested examples behind the EventCore guide.
//!
//! This crate has no API: its library target is empty, and nothing depends on
//! it. What it holds is in its `tests/` directory. Every Rust listing in the
//! [EventCore guide](https://jwilger.github.io/eventcore/)
//! is included from a test file, between `ANCHOR` comments, so the code a
//! reader sees in the book is code that compiles against the current API and
//! passes its tests. Nearly all of those files are there; two listings in the
//! experimental modeling chapter come from
//! `eventcore/tests/model_checker_assumption_test.rs`. A chapter and its listing cannot drift apart without a
//! test failing.
//!
//! Read the guide first. Come here when you want a listing in full, with its
//! imports and the test around it, or want to run one.
//!
//! # Where the listings are
//!
//! | Test target | Backs |
//! | --- | --- |
//! | [`library`](https://github.com/jwilger/eventcore/tree/main/eventcore-examples/tests/library) | The [tutorial](https://jwilger.github.io/eventcore/tutorial/01-first-command.html). It is the crate the tutorial's reader builds, one module per file the reader writes. |
//! | [`guide_concepts`](https://github.com/jwilger/eventcore/tree/main/eventcore-examples/tests/guide_concepts) | The Concepts chapters, starting with [Streams and consistency boundaries](https://jwilger.github.io/eventcore/concepts/streams.html). |
//! | [`guide_backends`](https://github.com/jwilger/eventcore/tree/main/eventcore-examples/tests/guide_backends) | The backend how-to guides: PostgreSQL, transactional projections, SQLite, the file store, and [writing a backend](https://jwilger.github.io/eventcore/how-to/custom-backend.html). |
//! | [`guide_howto`](https://github.com/jwilger/eventcore/tree/main/eventcore-examples/tests/guide_howto) | The remaining how-to guides: schema evolution, web handlers, observability, projections and automations in production, and [testing for conflicts and failures](https://jwilger.github.io/eventcore/how-to/testing-failures.html). |
//! | [`guide_coming_from`](https://github.com/jwilger/eventcore/tree/main/eventcore-examples/tests/guide_coming_from) | [EventCore for event sourcers](https://jwilger.github.io/eventcore/coming-from/event-sourcing.html), [EventCore for event modelers](https://jwilger.github.io/eventcore/coming-from/event-modeling.html) and the design guidelines. |
//! | [`guide_experimental`](https://github.com/jwilger/eventcore/tree/main/eventcore-examples/tests/guide_experimental) | The [experimental features](https://jwilger.github.io/eventcore/experimental/overview.html): the modeling layer and `eventcore-check`. |
//!
//! The other files in `tests/` are integration tests of the workspace that
//! the guide does not include. `doc_accuracy_test` is the guard that fails
//! when a guide chapter contains Rust that was typed into the chapter instead
//! of included from a file.
//!
//! # Run them
//!
//! From the repository root:
//!
//! ```sh
//! cargo test -p eventcore-examples                       # everything
//! cargo test -p eventcore-examples --test library        # the tutorial
//! cargo test -p eventcore-examples --test guide_howto    # one part of the guide
//! ```
//!
//! The PostgreSQL examples in `guide_backends` connect to the server that
//! `docker-compose up -d` starts, at `POSTGRES_HOST` and `POSTGRES_PORT`
//! (default `localhost:5433`). The tutorial's PostgreSQL test in `library`
//! runs only when `DATABASE_URL` is set and is skipped otherwise.
