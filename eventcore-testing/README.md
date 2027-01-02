# eventcore-testing

Test commands, projections and storage adapters through the public
[EventCore](https://docs.rs/eventcore) APIs. Add this crate with
`cargo add --dev eventcore-testing` and use the same version as `eventcore`.

- Use `TestScenario` to describe the initial history, execute a command and
  check its outcome. The [testing tutorial](https://jwilger.github.io/eventcore/tutorial/07-testing.html)
  walks through a lending example.
- [Exercise conflicts and failures](https://jwilger.github.io/eventcore/how-to/testing-failures.html)
  to verify what your application does when a write cannot proceed.
- Run `backend_contract_tests!` against an adapter before relying on it.
  The [backend guide](https://jwilger.github.io/eventcore/how-to/custom-backend.html)
  explains what the shared suite checks and what still needs backend-specific tests.

See the [API reference](https://docs.rs/eventcore-testing) for available helpers.
