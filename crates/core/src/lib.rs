//! Shared core of the Freefall Windows and Linux clients.
//!
//! Everything here is OS-neutral and runs on any machine: the wire protocol,
//! the session, the command grammar and event planning, the safety and
//! privacy rules, and fake OS backends. The `freefall-windows` and
//! `freefall-linux` crates add the real capture, accessibility and input
//! backends behind the traits in [`backend`].

pub mod backend;
pub mod brain_env;
pub mod consent;
pub mod disclosure;
pub mod fakes;
mod fixture_jpeg;
pub mod lines;
pub mod media;
pub mod owner;
pub mod plan;
pub mod privacy;
pub use freefall_protocol as protocol;
pub mod runner;
pub mod safety;
pub mod session;
pub mod transport;

pub use brain_env::BrainSpawnEnv;
pub use session::{CaptureOutcome, Client, ClientConfig, LivePhase, PendingConfirm};
