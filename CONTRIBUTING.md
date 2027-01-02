# Contributing to EventCore

Thank you for your interest in contributing to EventCore! This document provides guidelines and instructions for contributing to the project.

## Code of Conduct

By participating in this project, you agree to abide by our [Code of Conduct](CODE_OF_CONDUCT.md).

## Getting Started

1. Fork the repository
2. Clone your fork: `git clone https://github.com/YOUR_USERNAME/eventcore.git`
3. Add upstream remote: `git remote add upstream https://github.com/jwilger/eventcore.git`
4. Create a feature branch: `git checkout -b my-feature-branch`

## Development Setup

### Prerequisites

- Rust stable (2024 edition) for development. `rust-toolchain.toml` selects the stable channel; the minimum supported version is 1.95.
- Docker and Docker Compose (for PostgreSQL backend tests only)
- Nix (recommended) -- run `nix develop` for the correct toolchain and all dev dependencies

### Published crates

| Crate                | Purpose                                                            |
| -------------------- | ------------------------------------------------------------------ |
| `eventcore`          | Main library: `execute()`, `run_projection()`, re-exports          |
| `eventcore-types`    | Shared vocabulary: traits (`EventStore`, `CommandLogic`) and types |
| `eventcore-macros`   | `#[derive(Command)]` macro implementation                          |
| `eventcore-postgres` | PostgreSQL backend with ACID transactions and advisory locks       |
| `eventcore-sqlite`   | SQLite backend with optional SQLCipher encryption                  |
| `eventcore-memory`   | In-process store for tests and development                         |
| `eventcore-fs`       | File-based EventStore with deterministic git-merge reconciliation  |
| `eventcore-testing`  | Contract tests, chaos harness, `EventCollector`, `TestScenario`    |
| `eventcore-examples` | Integration tests demonstrating EventCore patterns                 |
| `eventcore-check`    | Experimental application inspection and scenario checking          |

Four other workspace members are not published: `eventcore-bench` for benchmarks,
`eventcore-demo` for the demo application, `eventcore-stress` for load tests and
`eventcore-model-contract-fixture` for cross-crate modeling tests.

### Guide and package documentation

The [guide](https://jwilger.github.io/eventcore/) tracks `main`, not individual
releases. CI checks the guide on pull requests and deploys the tested book to
GitHub Pages after a successful push build on `main`. To check a local edit,
run these commands from the repository root inside `nix develop`:

```sh
python3 scripts/check-guide.py
mdbook build docs/guide
python3 scripts/check-guide-entrypoints.py
```

Open `target/book/index.html`. Use relative links within the book and absolute
links to the rendered site from Rustdoc and package READMEs. Give each
published crate its own `README.md` and declare it in `Cargo.toml`.

### Initial Setup

```bash
# Enter development environment (recommended)
nix develop

# Start PostgreSQL (only needed for postgres backend tests)
docker-compose up -d

# Run tests to verify setup
cargo nextest run --workspace
```

### PostgreSQL tests fail with `VersionMissing`

The Compose volume persists across checkouts. If a test or commit hook reports
`postgres migration failed: VersionMissing(8)` after switching branches, the
local database may contain a migration that this checkout doesn't know about.
The number is the missing migration's version. Current checkouts validate
`eventcore_schema_versions`; 3.1.0 used `_sqlx_migrations`. Do not edit
these tables to suppress a mismatch. For a database you intend to upgrade,
follow the [PostgreSQL upgrade guide](https://jwilger.github.io/eventcore/how-to/postgres.html#upgrade-a-310-database).

If you need to keep the data, use the checkout that created it or point
the tests at a separate instance with `POSTGRES_HOST` and `POSTGRES_PORT`.
For a **disposable local test database only**, run the following from the
repository root. **`down -v` deletes the project's database volume and all its
data.** Never use it to repair a shared database.

```bash
docker-compose down -v
docker-compose up -d
# Wait for postgres to report healthy before rerunning the tests.
docker-compose ps
cargo nextest run --workspace
```

If your installation uses Compose v2, use `docker compose` in place of
`docker-compose`.

## Commit Guidelines

### Commit Message Format

This project uses [Conventional Commits](https://www.conventionalcommits.org/).
All commit messages and PR titles must follow this format:

```
type(scope): short description
```

**Types:**

| Type       | When to use                                  |
| ---------- | -------------------------------------------- |
| `feat`     | A new feature or capability                  |
| `fix`      | A bug fix                                    |
| `docs`     | Documentation-only changes                   |
| `style`    | Formatting, whitespace (no logic changes)    |
| `refactor` | Code restructuring without behavior change   |
| `test`     | Adding or updating tests                     |
| `chore`    | Maintenance, tooling, CI, dependency updates |

**Scopes** (optional but encouraged): `core`, `postgres`, `sqlite`, `memory`,
`testing`, `macros`, `types`, `examples`

**Examples:**

```
feat(core): add retry policy configuration to execute()

fix(postgres): prevent advisory lock leak on transaction rollback

refactor(types): extract StreamVersion validation into nutype

test(sqlite): add contract tests for SQLCipher encryption mode

chore: update workspace dependencies to latest compatible versions
```

Add a blank line and a body paragraph when the "why" needs explanation.
Never add `Co-Authored-By` trailers to commit messages.

### GPG Commit Signing (Recommended)

While not required, we encourage contributors to sign their commits with GPG for added security and authenticity.

#### Setting up GPG Signing

1. **Generate a GPG key** (if you don't have one):

   ```bash
   gpg --full-generate-key
   ```

   - Choose RSA and RSA (default)
   - Key size: 4096 bits
   - Expiration: Your preference (1-2 years recommended)
   - Use the email address associated with your GitHub account

2. **List your GPG keys**:

   ```bash
   gpg --list-secret-keys --keyid-format=long
   ```

   Look for a line like `sec rsa4096/3AA5C34371567BD2`

3. **Export your public key**:

   ```bash
   gpg --armor --export 3AA5C34371567BD2
   ```

   Copy the output including `-----BEGIN PGP PUBLIC KEY BLOCK-----` and `-----END PGP PUBLIC KEY BLOCK-----`

4. **Add the key to GitHub**:
   - Go to Settings → SSH / GPG Keys
   - Click "Add Key" under "Manage GPG Keys"
   - Paste your public key

5. **Configure Git to sign commits**:

   ```bash
   git config --global user.signingkey 3AA5C34371567BD2
   git config --global commit.gpgsign true
   ```

6. **Configure GPG agent** (for password caching):
   ```bash
   echo "default-cache-ttl 3600" >> ~/.gnupg/gpg-agent.conf
   echo "max-cache-ttl 86400" >> ~/.gnupg/gpg-agent.conf
   ```

#### Verifying Signed Commits

To verify signatures on existing commits:

```bash
git log --show-signature
```

To verify a specific commit:

```bash
git verify-commit <commit-hash>
```

## Development Workflow

1. **Create a feature branch** from `main`
2. **Make your changes** following our coding standards
3. **Write tests** for new functionality
4. **Run the test suite**: `cargo nextest run --workspace` (fallback: `cargo test --workspace`)
5. **Run linting**: `cargo clippy --all-targets --all-features -- -D warnings`
6. **Format code**: `cargo fmt --all`
7. **Commit your changes** with descriptive messages
8. **Push to your fork** and create a pull request

CI also builds the workspace on the minimum compiler with
`cargo +1.95.0 build --locked --workspace --all-features` (rustup syntax).
Keep the workspace `rust-version` and CI toolchain in sync. Every package
inherits that minimum, including new members. CI checks for `#[allow]` and
`#![allow]` in the facade's Rust sources, tests and examples. This is a
repository rule, not a build step imposed on downstream users.

## Testing

### Running Tests

```bash
# Run all tests (preferred)
cargo nextest run --workspace

# Run a specific test by name
cargo nextest run --workspace -E 'test(test_name)'

# Run a specific integration test file
cargo nextest run --test feature_name_test

# Fallback: standard cargo test
cargo test --workspace
```

> **Note:** `cargo nextest` is the primary test runner. Use `cargo test` only
> as a fallback when nextest is unavailable.

Nextest runs most tests in parallel. `.config/nextest.toml` limits three
groups that compete for shared resources:

- `macro-ui`: the `eventcore-macros` trybuild cases share a generated Cargo
  project and run one at a time. Don't run two copies of the suite against
  the same target directory.
- `postgres-projection`: run at most two tests in total across the transactional
  projection contract and projection reset binaries. Each uses its own schema,
  but migrations and commits share disk bandwidth. Run I/O-heavy jobs such as
  mutation builds separately from workspace tests: host stalls can exhaust the
  two-second run or three-second reset deadlines. The group limit does not
  serialize writers within a test.
- `postgres-database`: creating and dropping a database forces PostgreSQL
  checkpoints that can stall even schema-isolated tests. These fixtures
  reserve all nextest slots and run last. Include new database-level
  fixtures in this override. Do not run another suite against the same
  server at the same time; the reservation applies to one nextest run.

Check membership with `cargo nextest show-config test-groups --workspace`.
The PostgreSQL backend contracts use a separate schema per test, not a new
physical database. The fixture drops its schema on return or panic. Older
checkouts left `test_<uuid>` databases behind; the suite never deletes those.

The transactional projection tests simulate a lost commit acknowledgement
by disconnecting a proxy. Keep `TCP_NODELAY` on both proxy sockets: the
proxy forwards each message in several small writes, and delayed TCP
acknowledgements can consume the runner's two-second deadline.
Closing the socket does not mean PostgreSQL has
released the session's advisory lock. Before starting recovery, the fixture
checks `pg_stat_activity` for that backend PID and fails if it does not go
away within two seconds. Do not retry the projection to hide a busy lock.

For leadership cancellation tests, route the connection through a TCP relay
on the same current-thread runtime. A direct connection can receive a reply
during the very first poll; the relay cannot forward the unlock until the
test yields. This makes dropping a pending release reproducible.

For a disposable Compose volume, use the [reset instructions](#postgresql-tests-fail-with-versionmissing).

### Writing Tests

- Write unit tests for pure functions
- Write integration tests for database operations
- Use property-based testing for invariants
- Follow the existing test patterns in the codebase

### Mutation Testing

Run `cargo mutants` to verify test suite quality. Zero surviving mutants is
required -- every behavioral mutation the tool introduces must be caught by at
least one test.

### Pre-Commit Hooks

Pre-commit hooks are enforced via the pre-commit framework
(`.pre-commit-config.yaml`). They
run formatting, linting, and dependency checks automatically on each commit.
Keep hooks green before pushing.

## Branching Workflow

1. **Create a feature branch** from `main`: `git checkout -b type/description`
2. **Make commits** using Conventional Commits
3. **Push and create a PR**: `git push -u origin <branch>` then `gh pr create`
   (or open the PR from GitHub)
4. **PRs are squash-merged** into `main`

### Best Practices

1. **Small, focused PRs** - Each PR should be independently reviewable
2. **One task per PR** - Link the relevant GitHub issue (for example, `Fixes #123`) when applicable
3. **Descriptive branch names** - e.g. `feat/add-user-model`
4. **Submit early** - Create draft PRs to show intent

## Task Tracking

[GitHub Issues](https://github.com/jwilger/eventcore/issues) is the sole project
tracker. Search open and closed issues before filing a bug or feature request.
If an issue already covers the work, add new evidence there rather than opening
a duplicate. Report vulnerabilities privately following [SECURITY.md](SECURITY.md).

## Pull Request Process

1. **Update documentation** for any changed functionality
2. **Add tests** for new features
3. **Ensure CI passes** - all checks must be green
4. Changelogs are auto-generated by release-plz from Conventional Commit messages. Do not manually edit per-crate `CHANGELOG.md` files
5. **Request review** from maintainers

### PR Title Format

Use clear, descriptive titles:

- ✅ "Add snapshot support for event streams"
- ✅ "Fix race condition in concurrent command execution"
- ❌ "Fix bug"
- ❌ "Update code"

## Security

Please review our [Security Policy](SECURITY.md) for guidelines on:

- Reporting vulnerabilities
- Security best practices for contributions
- Dependency management

### Security Checklist for Contributors

Before submitting your PR, ensure:

- [ ] No hardcoded secrets or credentials
- [ ] All user input is validated using `nutype` types
- [ ] SQL queries use parameterized statements (via `sqlx`)
- [ ] Error messages don't leak sensitive information
- [ ] New dependencies are justified and from reputable sources
- [ ] Tests don't contain real credentials or PII

## Code Style

### Rust Guidelines

1. **Follow Rust idioms** - use `clippy` to catch anti-patterns
2. **Use meaningful names** - prefer clarity over brevity
3. **Document public APIs** - all public items need doc comments
4. **Prefer composition** - small, focused functions that compose
5. **Handle errors explicitly** - use `Result` types, avoid `unwrap()`

### Type-Driven Development

EventCore follows strict type-driven development principles:

1. **Types first** - design types that make illegal states unrepresentable
2. **Parse, don't validate** - use smart constructors with `nutype`
3. **No primitive obsession** - wrap primitives in domain types
4. **Total functions** - handle all cases explicitly

Example:

```rust
// Good: Domain type with validation
#[nutype(
    sanitize(trim),
    validate(not_empty, len_char_max = 255),
    derive(Debug, Clone, PartialEq, Eq, Hash, AsRef, Into, Serialize, Deserialize)
)]
pub struct StreamId(String);

// Bad: Using raw String
pub fn process_stream(stream_id: String) { ... }

// Good: Using domain type
pub fn process_stream(stream_id: StreamId) { ... }
```

## Documentation

### Code Documentation

- Document all public APIs with doc comments
- Include examples in doc comments where helpful
- Explain "why" not just "what"
- Document invariants and assumptions

### User Documentation

When adding new features:

1. Update relevant sections in `/docs`
2. Add examples to `/eventcore-examples` if applicable
3. Update API documentation

## Questions?

- Open an [issue](https://github.com/jwilger/eventcore/issues) for questions
- Check existing issues before creating new ones
- Join our community chat (to be added)

## Recognition

Contributors will be recognized in:

- The project README
- Release notes
- Special thanks in documentation

Thank you for contributing to EventCore!
