# Summary

[Introduction](introduction.md)

# Foundations

- [Event sourcing from first principles](foundations/event-sourcing.md)
- [Event modeling](foundations/event-modeling.md)
- [Modeling the library](foundations/modeling-the-library.md)

# Tutorial: build a lending library

- [Record a first event](tutorial/01-first-command.md)
- [State and business rules](tutorial/02-state-and-rules.md)
- [One decision, two streams](tutorial/03-multi-stream.md)
- [Discovering streams at run time](tutorial/04-dynamic-streams.md)
- [Read models](tutorial/05-read-models.md)
- [Automations](tutorial/06-automations.md)
- [Testing](tutorial/07-testing.md)
- [A durable store](tutorial/08-durable-store.md)

# Concepts

- [Streams and consistency boundaries](concepts/streams.md)
- [How a command executes](concepts/command-execution.md)
- [Concurrency and retries](concepts/concurrency.md)
- [Events](concepts/events.md)
- [Projections](concepts/projections.md)
- [Errors](concepts/errors.md)
- [Command-state snapshots](concepts/snapshots.md)
- [Design guidelines](concepts/design-guidelines.md)

# How-to guides

- [Choose a backend](how-to/choose-a-backend.md)
- [Run on PostgreSQL](how-to/postgres.md)
- [Project transactionally in PostgreSQL](how-to/postgres-transactional-projections.md)
- [Run on SQLite](how-to/sqlite.md)
- [Store events in files and merge with git](how-to/file-store.md)
- [Write an event store backend](how-to/custom-backend.md)
- [Evolve event schemas](how-to/schema-evolution.md)
- [Call EventCore from a web handler](how-to/web-handlers.md)
- [Observe execution](how-to/observability.md)
- [Run projections in production](how-to/projections-in-production.md)
- [Run automations in production](how-to/automations.md)
- [Test for conflicts and failures](how-to/testing-failures.md)

# Coming from elsewhere

- [EventCore for event sourcers](coming-from/event-sourcing.md)
- [EventCore for event modelers](coming-from/event-modeling.md)

# Experimental features

- [What experimental means](experimental/overview.md)
- [The modeling layer and model check](experimental/modeling.md)
- [Checking scenarios with eventcore-check](experimental/eventcore-check.md)

# Reference

- [Crates and feature flags](reference/crates.md)
- [Configuration and defaults](reference/configuration.md)
- [Error reference](reference/errors.md)
- [Glossary](reference/glossary.md)
- [Design decisions](reference/adrs.md)
