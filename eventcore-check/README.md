# eventcore-check

Experimental offline companion to [EventCore](https://github.com/jwilger/eventcore).
Use it during an Event Modeling workshop or in application tests. It is not
middleware and its API may change outside a major release.

## Review a TEML workflow

```sh
cargo install eventcore-check --features experimental-teml --locked
eventcore-check path/to/workflow.teml.yaml
```

The CLI reads a TEML beta-001 root and local parts, not application code. It
prints a content fingerprint and scenario count. Exit `0` means no structural
questions were found, `1` means review the questions on stderr, and `2` means
invalid usage or rejected input. A missing direct source can indicate a
calculation rather than a defect. `--exact-givens` additionally asks about
whole example facts with no matching producer example. Use `--grouped` to
show repeated questions once with all locations, without changing exit status.

## Test actual behavior

```sh
cargo add --dev eventcore-check --features experimental-teml
```

Bind your commands, projectors and automations independently of the model.
Use `Workflow::compare` to check the contracts and `Workflow::run` to run the
examples against a separately approved revision. For a private adapter,
`Workflow::scenarios` selects one nonempty slice at that revision. Pass
`Scenario::input()` to the adapter and check its actual result with
`Scenario::check_outcome`. This does not establish contract coverage.

Use `--features experimental-check` instead for Rust-only probes and
inspection. No APIs are enabled by default. Keep the checker out of
production connections; it executes your code and cannot establish purity,
the absence of undeclared dependencies or correctness for every input.

See the [manual and limits](https://github.com/jwilger/eventcore/blob/main/docs/manual/05-advanced-topics/07-scenario-model-checking.md)
and [executable examples](https://github.com/jwilger/eventcore/tree/main/eventcore-check/tests).
