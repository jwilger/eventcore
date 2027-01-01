# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Experimental TEML checker

- Declare screen input origins, computed event properties and separate automation decisions with `x-eventcore-origins`, `x-eventcore-derived` and `x-eventcore-handler`. The latter adds separate handler scenarios and coverage.
- Limit a shared domain error enum per command with `Binding::with_rejections`. Returning an excluded refusal is an error.
- Report incomplete analysis even when the 500-finding limit is exceeded.
- Use `-h`/`--help` and `-V`/`--version` without a model. Flags can follow the path. Unknown flags now produce a usage error; use `--` before a path starting with `-`.

## [3.1.0](https://github.com/jwilger/eventcore/compare/eventcore-check-v3.0.0...eventcore-check-v3.1.0) - 2026-12-31

### Experimental TEML checker

- Validate named records, group repeated diagnostics with `--grouped`, and select revision-pinned scenarios for private adapters with `Workflow::scenarios` ([#52](https://github.com/jwilger/eventcore/pull/52)).
- Distinguish missing information paths from plausible transformations. Use `--sources` or `Workflow::design_report` to see direct candidates separately from open questions ([#54](https://github.com/jwilger/eventcore/pull/54)).
- A matching field name and type alone no longer suffice. Expect additional questions when example values or context disagree. Candidates are not proof of use or correctness.

## [3.0.0](https://github.com/jwilger/eventcore/releases/tag/eventcore-check-v3.0.0) - 2026-12-30

### First release

- Check slice-local history and run application scenarios offline ([#46](https://github.com/jwilger/eventcore/pull/46)). Enable `experimental-check` for Rust tests or `experimental-teml` for TEML and the CLI. Neither feature is enabled by default.
- Install the companion with `cargo install eventcore-check --version 3.0.0 --features experimental-teml --locked` ([#50](https://github.com/jwilger/eventcore/pull/50)).
