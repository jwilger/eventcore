---
name: macro-codegen
summary: Procedural macros generating CommandStreams implementations and business rule validation helpers.
---

## Experimental modeled macro registration

When `experimental-model-check` is enabled, modeled derives and `mapping!`
emit `inventory::submit!` through an EventCore-owned hidden macro. Without
that feature the same hook expands to nothing, so production modeling builds
contain no checker registration metadata.

# Macro Codegen

Compile-time code generation that eliminates command boilerplate. The `#[derive(Command)]` macro generates `CommandStreams` implementations from struct field annotations, while `require!` provides ergonomic business rule validation.

## Overview

The macro system separates infrastructure concerns (stream declarations) from domain logic (apply/handle). Developers annotate command struct fields with `#[stream]` and the macro generates the `CommandStreams` trait implementation automatically.

## Architecture

### `#[derive(Command)]`

**Input:** A named-field struct with `#[stream]` fields. The generated impl preserves lifetimes, type and const parameters and the `where` clause.

**Output:** A `CommandStreams` implementation that returns `StreamDeclarations` from the annotated fields.

```rust
#[derive(Command)]
struct TransferMoney {
    #[stream]
    source_account: StreamId,
    #[stream]
    dest_account: StreamId,
    amount: u64,
}

// Generates:
impl CommandStreams for TransferMoney {
    fn stream_declarations(&self) -> StreamDeclarations {
        let mut streams = Vec::new();
        for id in [
            StreamIdentity::as_stream_id(&self.source_account).clone(),
            StreamIdentity::as_stream_id(&self.dest_account).clone(),
        ] {
            if !streams.contains(&id) {
                streams.push(id);
            }
        }
        StreamDeclarations::try_from_streams(streams).expect("nonempty, distinct streams")
    }
}
```

**Validation (compile-time errors):**

- At least one `#[stream]` field required
- `#[stream]` fields implement `StreamIdentity`, directly or through the single-field newtype derive. Both stable and modeled commands use this trait.
- Only named structs (no tuple or unit structs)
- `#[stream]` attribute takes no parameters

### `require!` Macro

Ergonomic early-return for business rule validation in `handle()` methods:

```rust
require!(balance >= amount, "insufficient-funds");
// Expands to:
if !(balance >= amount) {
    return Err(Into::<CommandError>::into(format!("insufficient-funds")));
}
```

The error argument is anything implementing `Into<CommandError>`. Typed error
enums (with a `From<MyError> for CommandError` impl) are preferred over string
literals.

String literals are format strings, even without trailing arguments. For example, `require!(cond, "need {n}, have {have}", n = need)` formats only on refusal. Use `{{` and `}}` for literal braces. Non-literal message expressions are not formatted again.

Events are produced by returning `NewEvents` from `handle()`; there is no
`emit!` macro.

## Files

| File                                                  | Description                                    |
| ----------------------------------------------------- | ---------------------------------------------- |
| `eventcore-macros/src/lib.rs`                         | `#[derive(Command)]` proc macro implementation |
| `eventcore/src/lib.rs`                                | `require!` macro definition                    |
| `eventcore-macros/tests/trybuild.rs`                  | Compile-time error test harness                |
| `eventcore-macros/tests/command_macro.rs`             | Compile-time coverage tests                    |
| `eventcore-macros/tests/command_derive_macro_test.rs` | Runtime integration tests                      |
| `eventcore-macros/tests/require_macro_test.rs`        | require! macro tests                           |

## Related Systems

- [command-execution](command-execution.md) — Commands that macros generate code for
- ADR-006: Command macro design (infrastructure separate from domain logic)
