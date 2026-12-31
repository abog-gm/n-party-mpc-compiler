//! Shamir sharing and a semi-honest, in-process arithmetic MPC simulator.
mod preprocess;
mod shamir;
mod simulator;
mod truncation;

pub use shamir::{Shamir, SharingError};
pub use simulator::{run, MpcError, Run, RunStats};
