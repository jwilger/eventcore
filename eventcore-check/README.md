# eventcore-check

`eventcore-check` checks the Given/When/Then scenarios of an event model
against each other and against the commands and projectors of an
[EventCore](https://github.com/jwilger/eventcore) application. It is a library
and a command-line program of the same name.

The whole crate is experimental. Its API, its checks and its output format may
change or be removed without a major version bump, so pin the exact version. It has no role at run time:
use it in tests or install it as a tool, and keep it out of production
builds.

It makes three separate checks:

| Check               | Needs                             | Tests whether                                                                                                          |
| ------------------- | --------------------------------- | ---------------------------------------------------------------------------------------------------------------------- |
| Design check        | A model document                  | The examples hang together: each Given event is produced by some example, and each asserted value has a visible source |
| Contract comparison | The document and bound Rust types | The document's commands, events, refusals and triggers match what the code declares                                    |
| Scenario run        | Bound Rust code                   | The real command or projector, given this history, produces this result                                                |

## Cargo features

The crate compiles to an empty library unless you enable a feature.

| Feature              | Effect                                                                                                                                              |
| -------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------- |
| `experimental-check` | The library API: bind real commands and projectors in an `Application`, inspect their contracts, and run single examples against them               |
| `experimental-teml`  | Adds the `teml` module, which reads [TEML](https://teml.org/) event model documents, and the `eventcore-check` binary. Enables `experimental-check` |

## Check a model from the command line

The command-line program runs the design check on a TEML document (version
beta-001). It reads the model and never your application code.

```sh
# From the root of this checkout:
cargo install --path eventcore-check --features experimental-teml --locked
eventcore-check --help
eventcore-check --version
```

```text
eventcore-check [--exact-givens] [--grouped] [--sources] [--] ROOT.teml.yaml
```

Use `-h`/`--help` for usage or `-V`/`--version` for the installed version.
Both print to standard output without reading a file. These options are new
since 3.1.0. To check a model, pass exactly one file, with flags before or
after it. Use `--` before a file name starting with `-`, for example
`eventcore-check --grouped -- -draft.yaml`. Unknown flags are usage errors.

The program prints the document's revision, a SHA-256 fingerprint of the root file and
every included file, with the number of scenarios, and ends with a summary
line. Both go to standard output. Findings go to standard error, one per
line. Each finding is a question, because the tool cannot tell a mistake from
a legitimate calculation: a value with no direct source may be computed by
the command.

| Flag             | Effect                                                                                                                                                                                                                                             |
| ---------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `--exact-givens` | Adds a stricter pass, which can add findings: each Given event must match, property for property, an event that some successful scenario asserts in its Then                                                                                       |
| `--grouped`      | Prints each distinct message once, with its number of occurrences and every location. Changes neither the findings nor the exit code                                                                                                               |
| `--sources`      | Lists up to 500 source candidates, including declared origins and derivations. They do not prove actual use. Changes neither the findings nor the exit code                                                                                        |

| Exit code | Meaning                                                     |
| --------- | ----------------------------------------------------------- |
| `0`       | No findings, or help or version printed                     |
| `1`       | The file loaded and there is at least one finding to review |
| `2`       | Wrong usage, or the input could not be read or was rejected |

The checkout adds three experimental extensions not in 3.1.0:

- Declare each screen input on its trigger with `x-eventcore-origins: {title: entered}`
  (`entered`, `observed` or `displayed`).
- Declare computed fields on a decision with `x-eventcore-derived: {LoanOpened: {due: [today]}}`.
  The check requires the named When inputs but does not verify the calculation.
- Add `x-eventcore-handler` with a unique binding `name` and its own change
  `specs` to an automation slice. Both the selection of the command and the
  handler's successful decision need grounded histories to establish an event.

All remaining findings affect the exit status, including separate warnings
for exceeding 500 findings and for incomplete analysis. Truncating the list
of source candidates does not. See the [guide](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/experimental/eventcore-check.md)
for examples. Use a matching checkout for these extensions.

## Check real behavior in a test

Add the crate as a dev-dependency, with `schemars` for the schema derives the
bound types need:

```toml
[dev-dependencies]
eventcore-check = { version = "=3.1.0", features = ["experimental-teml"] }
schemars = "1.2"
```

An `Application` is the set of bindings you choose to check, each registered
under the name of the slice it implements. A binding names a command type, its
refusal type, and a `Scope` that states which events may reach the command,
which it may commit, and who may trigger it. Nothing is discovered
automatically. On main, use `Binding::with_rejections` to limit a shared
refusal enum to the variants a command may return. By default every variant
needs coverage. A refusal outside the selected set fails the run.

```rust
use eventcore_check::teml::Workflow;
use eventcore_check::{Application, Binding, Scope};

let mut app = Application::default();
app.register(
    "LendCopy",
    Binding::command::<LendCopy, LendCopyError>(
        "LendCopy",
        Scope {
            history: [
                "MemberJoined".into(),
                "LoanOpened".into(),
                "CopyAcquired".into(),
                "CopyLent".into(),
            ]
            .into(),
            outputs: ["CopyLent".into(), "LoanOpened".into()].into(),
            sources: ["system:CirculationDesk".into()].into(),
            no_op: false,
        },
    )?,
)?;

let workflow = Workflow::load(std::path::Path::new("library.teml.yaml"))?;
let questions = workflow.check();
let contract_findings = workflow.compare(&app);
let report = workflow.run(&app, REVIEWED_REVISION).await?;
```

`Workflow::check` returns the findings of the design check,
`Workflow::compare` compares each slice with the binding of the same name, and
`Workflow::run` executes every scenario against the real code on a fresh
in-memory store. `run` executes nothing unless its second argument equals the
document's revision, which stops a test from passing against a model that
changed without review. Supply the reviewed revision from somewhere the code
change cannot also change, such as a protected CI variable.

With `experimental-check` alone, `Application::run` executes one example
written in Rust, and the `probe` module runs a typed command or projector
against typed events.

## What a clean result does not prove

A scenario run shows that for these inputs the real code produced these
results, once, on an in-memory store, with one attempt. It says nothing about
other inputs, your production store, concurrent writers or retries. The design
check reasons about names, types and example values, and proves no business
rule.

The checker is not a sandbox. Bindings execute your real constructors, command
logic and projectors, so run it on trusted code with synthetic data and no
production credentials.

[Checking scenarios with eventcore-check](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/experimental/eventcore-check.md)
is the full chapter: the TEML subset the tool reads, what the bound types must
provide, how to read findings, and the input limits.
[What experimental means](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/experimental/overview.md)
gives the compatibility terms, and the crate's
[tests](https://github.com/jwilger/eventcore/tree/main/eventcore-check/tests)
hold further executable examples.

## License

MIT. See the
[LICENSE](https://github.com/jwilger/eventcore/blob/main/LICENSE) file.
