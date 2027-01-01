//! Compiled examples for the guide chapters "EventCore for event sourcers",
//! "EventCore for event modelers" and "Design guidelines".
//!
//! The modules follow the tutorial's lending library: the shared events, one
//! state-change slice, one state-view slice and one automation. `unique_email`
//! adds a uniqueness rule that the tutorial's model does not have.

mod catalog;
mod lend_copy;
mod library;
mod reserve_copy;
mod support;
mod unique_email;
mod validated_types;
