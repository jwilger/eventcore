//! Compiled and tested examples for the how-to guides in `docs/guide/src/how-to/`:
//! schema evolution, web handlers, observability, projections in production,
//! automations, and testing for conflicts and failures.
//!
//! Each submodule backs one chapter. `library` holds the small lending-library
//! model they share and `support` holds test helpers.

mod automations;
mod library;
mod observability;
mod projections;
mod schema_evolution;
mod support;
mod testing_failures;
mod web_handlers;
