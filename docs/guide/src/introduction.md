# Introduction

EventCore is a Rust library for building event-sourced applications. Where a
conventional application keeps the current state of its data and overwrites
it, an event-sourced one records each change as an event, a fact that is never
edited afterwards, and works out the current state from that history. With
EventCore you write commands, which decide what events to record, and
projectors, which turn recorded events into the read models your application
queries. EventCore reads the history a command needs, runs your decision,
stores the new events, and runs the command again if someone else changed that
history in the meantime.

This book teaches that way of building software with EventCore, from a first
command to a system running on a durable store.

## Who this book is for

You need working Rust: traits, enums, `Result`, and derive macros should be
familiar. Commands are executed from `async` code, so you also need the basics
of `async`/`.await` and an async runtime such as Tokio. You need no experience
with event sourcing, Event Modeling, or domain-driven design: the book starts
from a database table and builds every idea from there.

## How to read it

The parts serve different needs and can be read in any order.

| If you | Read |
| --- | --- |
| are new to event sourcing | [Foundations](foundations/event-sourcing.md), which teaches the ideas without any EventCore API; then the [Tutorial](tutorial/01-first-command.md), which builds one application step by step; then [Concepts](concepts/streams.md) |
| already build event-sourced systems | [EventCore for event sourcers](coming-from/event-sourcing.md), then [Concepts](concepts/streams.md) |
| already practice Event Modeling | [EventCore for event modelers](coming-from/event-modeling.md), then [Concepts](concepts/streams.md) |
| need the exact behavior of one part of EventCore | [Concepts](concepts/streams.md) |
| have a specific job to do | the [How-to guides](how-to/choose-a-backend.md), which assume you know the concepts |
| need a default, an error, or the meaning of a term | the Reference part, which includes a [glossary](reference/glossary.md) |

One example runs through every part: a public library that lends physical
copies of books to its members. Foundations designs it and the Tutorial builds
it.

## What is different about EventCore

Events are kept in streams, each the ordered history of one thing, such as one
library member or one physical copy of a book. A common way to build
event-sourced systems, the aggregate pattern, ties every decision to a single
stream: the code loads one stream, decides, and writes back to that stream
only. A rule that depends on two histories (a copy may be lent only if it is
on the shelf and the member is under the loan limit) does not fit in one such
decision.

In EventCore, each command names the streams its decision depends on, and
EventCore reads all of them. The command's events are then stored in those
streams together or not at all, and only if none of the streams the command
read has changed since it read them, including a stream it read and wrote
nothing to. If one has changed, nothing is stored and the command runs again
against the new history.

The set of streams does not have to be known in advance. A command can read
one stream, learn from its history which other streams matter, and have those
included in the same decision. State belongs to the command as well: each
command computes from the events only what its own decision needs, so no
shared object per stream grows with every feature.

If these paragraphs used words you do not know yet,
[The unit of consistency](foundations/event-sourcing.md#the-unit-of-consistency)
in Foundations builds up to the same design from first principles.
[Streams and consistency boundaries](concepts/streams.md) states the guarantee
exactly, and [EventCore for event sourcers](coming-from/event-sourcing.md)
compares the design with the ones you may already use.

## What you get

EventCore keeps its events in an event store you choose. An in-memory store
serves tests and examples, SQLite and PostgreSQL stores keep events in a
database, and a file store keeps them in files that can be merged with git.
They differ in more than where the events go;
[Choose a backend](how-to/choose-a-backend.md) compares them.

This book tracks `main` after 3.1.0. There is one site, not a separate book
for each release. For the API of a released version, use the version selector
on [docs.rs](https://docs.rs/eventcore). You can select any
of the four stores with a [feature of `eventcore`](reference/crates.md#which-crates-to-depend-on):
`memory`, `sqlite`, `postgres` or `fs`. No store is enabled by default.

The published 3.1.0 release lacks the `memory` and `fs` features. If you use
that release, check the upgrade notes before relying on the new
[SQLite](how-to/sqlite.md#protect-stored-events) or
[PostgreSQL](how-to/postgres.md#upgrade-a-310-database) protections for stored events.

All crates share one version number and follow semantic versioning. All four
stores pass the same
[contract test suite](how-to/custom-backend.md#what-passing-proves),
which is published so that you can run it against a store of your own. Where
EventCore has a known defect that changes what you can rely on, the chapter
that covers the behavior says so and links the issue.

Some APIs sit behind feature flags whose names start with `experimental-`. They
are off by default and are not covered by the stable compatibility guarantee;
[What experimental means](experimental/overview.md) explains the terms.
