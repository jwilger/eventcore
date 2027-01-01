//! Tested examples for the storage-backend how-to guides in `docs/guide`.
//!
//! Each module backs one chapter under `docs/guide/src/how-to/`. The chapters
//! include the regions between `ANCHOR` comments, so the code a reader sees is
//! the code these tests run.

mod custom_backend;
mod differences;
mod domain;
mod file_store;
mod local_reads;
mod postgres;
mod postgres_projections;
mod sqlite;
