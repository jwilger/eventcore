//! The lending library built in the tutorial part of the EventCore guide
//! (`docs/guide/src/tutorial/`).
//!
//! The tutorial's reader builds a crate named `lending-library` with a
//! library and a small binary. This test target is that crate: every module
//! file here is the reader's file of the same name in `src/`, and the guide
//! includes these files by anchor, so the code in the book is the code
//! compiled and tested here. Three things differ, all in this file:
//!
//! - The `mod` declarations below are the reader's `src/lib.rs`, one group
//!   per chapter.
//! - The `main` function at the end is the reader's `src/main.rs`.
//! - `first_command` is the reader's `tests/first_command.rs` from chapter 1,
//!   and `more_tests` holds tests the book does not show.

// The reader's binary names the library `lending_library`. This makes that
// path resolve to this crate.
extern crate self as lending_library;

mod first_command;
mod more_tests;

// ANCHOR: lib_ch2
pub mod acquire_copy;
pub mod domain;
pub mod errors;
pub mod events;
pub mod join_library;

#[cfg(test)]
mod acquiring_test;
#[cfg(test)]
mod support;
// ANCHOR_END: lib_ch2

// ANCHOR: lib_ch3
pub mod copy_status;
pub mod lend_copy;
pub mod place_hold;

#[cfg(test)]
mod fixtures;
#[cfg(test)]
mod lending_test;
#[cfg(test)]
mod racing_store;
// ANCHOR_END: lib_ch3

// ANCHOR: lib_ch4
pub mod return_copy;

#[cfg(test)]
mod returning_test;
// ANCHOR_END: lib_ch4

// ANCHOR: lib_ch5
pub mod projections;

#[cfg(test)]
mod eventually;
#[cfg(test)]
mod read_models_test;
// ANCHOR_END: lib_ch5

// ANCHOR: lib_ch6
pub mod automation;
pub mod reserve_copy;

#[cfg(test)]
mod automation_test;
// ANCHOR_END: lib_ch6

// ANCHOR: lib_ch7
#[cfg(test)]
mod testing_test;
// ANCHOR_END: lib_ch7

// ANCHOR: lib_ch8
pub mod desk;
pub mod stores;
pub mod tables;

#[cfg(test)]
mod desk_test;
#[cfg(test)]
mod stores_test;
// ANCHOR_END: lib_ch8

// ANCHOR: lib_postgres
pub mod postgres_store;

#[cfg(test)]
mod postgres_test;
// ANCHOR_END: lib_postgres

// ANCHOR: binary
use std::path::Path;

use lending_library::desk::Desk;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let directory = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "library-data".to_string());
    let desk = Desk::open(Path::new(&directory)).await?;

    for line in std::io::stdin().lines() {
        let today = chrono::Local::now().date_naive();
        println!("{}", desk.request(&line?, today).await);
    }

    desk.close().await;
    Ok(())
}
// ANCHOR_END: binary
