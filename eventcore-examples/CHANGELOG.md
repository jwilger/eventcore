# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v1.0.1.html).

## [Unreleased]

## [4.0.0](https://github.com/jwilger/eventcore/compare/eventcore-examples-v3.1.0...eventcore-examples-v4.0.0) - 2027-01-02

### Bug Fixes

- *(sqlite)* reject configured keys when SQLCipher is unavailable
- *(postgres)* finish leadership cleanup without replacing projection results
- *(projection)* account for every selected row before advancing
- *(projection)* select historical event names and match literal prefixes
- *(command)* validate no-ops and multi-stream refusals
- *(fs)* reconcile only explicitly settled branch histories
- *(fs)* bind cached command state to canonical stream prefixes
- *(postgres)* [**breaking**] share projector locks and await leadership handoff
- *(projections)* [**breaking**] distinguish standby contention and fence lost leaders
- *(stores)* [**breaking**] replay stored JSON incrementally without rounding integers
- *(postgres)* [**breaking**] isolate migration history and make checkpoint migrations explicit
- *(stores)* protect SQL event history and allow append-only PostgreSQL roles
- *(stores)* [**breaking**] preserve backend causes and identify the failed operation
- *(fs)* [**breaking**] converge identical decisions and preflight every fork
- *(postgres)* [**breaking**] distinguish rejected commits and stop projections at safe boundaries
- *(testing)* isolate collectors and reject partial scenario results
- *(projection)* support guarded replay and cooperative catch-up
- *(testing)* support replay-only stores and local contract factories
- *(stores)* preserve command and projection capabilities through wrappers
- *(api)* expose application types through the facade
- *(macros)* preserve generic commands and format refusals lazily
- *(build)* declare and verify Rust 1.95 and document optional APIs
- *(check)* ground automated decisions and scope workflow evidence

### Documentation

- *(guide)* add the EventCore guide as a tested mdBook
- rewrite the API documentation for every crate
- retire the old manual and point the READMEs at the guide
- *(guide)* deploy the tested book and link each package to rendered examples

### Features

- *(fs)* refresh an open store after a completed Git merge

### Testing

- *(examples)* bound desk polling by elapsed time

## [3.1.0](https://github.com/jwilger/eventcore/compare/eventcore-examples-v3.0.0...eventcore-examples-v3.1.0) - 2026-12-31

### Dependencies

- Version bump for workspace lockstep with EventCore 3.1.0. No crate-specific source changes.

## [3.0.0](https://github.com/jwilger/eventcore/compare/eventcore-examples-v2.2.0...eventcore-examples-v3.0.0) - 2026-12-30

### Dependencies

- Version bump for workspace lockstep with EventCore 3.0.0. No crate-specific source changes.

## [1.0.1](https://git.johnwilger.com/Slipstream/eventcore/compare/eventcore-examples-v1.0.0...eventcore-examples-v1.0.1) - 2026-06-15

### Testing

- harden doctests and guard docs against fabricated APIs ([#426](https://git.johnwilger.com/Slipstream/eventcore/pulls/426))

## [1.0.0](https://git.johnwilger.com/Slipstream/eventcore/compare/eventcore-examples-v0.9.0...eventcore-examples-v1.0.0) - 2026-06-13

### Features

- _(eventcore)_ [**breaking**] streaming reads for read_stream ([#364](https://git.johnwilger.com/Slipstream/eventcore/pulls/364)) ([#414](https://git.johnwilger.com/Slipstream/eventcore/pulls/414))

## [0.8.1](https://git.johnwilger.com/Slipstream/eventcore/compare/eventcore-examples-v0.8.0...eventcore-examples-v0.8.1) - 2026-06-13

### Deps

- _(deps)_ bump the minor-and-patch group across 1 directory with 11 updates ([#383](https://git.johnwilger.com/Slipstream/eventcore/pulls/383))
- _(deps)_ bump nutype from 0.6.2 to 0.7.0 ([#381](https://git.johnwilger.com/Slipstream/eventcore/pulls/381))

## [0.7.0](https://github.com/jwilger/eventcore/compare/eventcore-examples-v0.6.0...eventcore-examples-v0.7.0) - 2026-04-13

### Bug Fixes

- improve error message consistency, context, and safety across all crates ([#352](https://github.com/jwilger/eventcore/pull/352))

### Features

- add required event_type_name() to Event trait for stable storage ([#344](https://github.com/jwilger/eventcore/pull/344))
- add TestScenario GWT testing helpers to eventcore-testing ([#346](https://github.com/jwilger/eventcore/pull/346))

### Miscellaneous Tasks

- consolidate workspace lints and enforce strict lint policy ([#351](https://github.com/jwilger/eventcore/pull/351))

### Refactoring

- replace into_inner() with into() for nutype domain types ([#334](https://github.com/jwilger/eventcore/pull/334))
- expose projection config via free function API, then reduce public surface ([#357](https://github.com/jwilger/eventcore/pull/357))

## [0.5.1](https://github.com/jwilger/eventcore/compare/eventcore-examples-v0.5.0...eventcore-examples-v0.5.1) - 2026-02-22

### Features

- add eventcore-examples crate ([#285](https://github.com/jwilger/eventcore/pull/285))
- migrate integration tests to eventcore-examples and add deterministic store ([#295](https://github.com/jwilger/eventcore/pull/295))

### Miscellaneous Tasks

- release v0.1.3 ([#59](https://github.com/jwilger/eventcore/pull/59))

### Deps

- _(deps)_ bump the minor-and-patch group with 14 updates
