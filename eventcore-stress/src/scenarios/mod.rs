//! The stress scenarios, one module each. Every `run` function builds a store for the chosen backend and returns a report.

pub mod contention;
pub mod pool_saturation;
pub mod projection;
pub mod throughput;
pub mod transfers;
