//! Volatile voice sessions. Audio stays in the native process; transcripts never enter the journal.
//! Runtime drives the controller with key edges, helper events and cloud completions.
mod controller;
mod model;
mod press;

pub mod function;
pub mod handoff;
pub mod initialization;
pub mod native;
pub mod routes;
pub mod setup;
pub mod transcripts;

pub use controller::Controller;
pub use model::{Gesture, Preferences, Processing, RouteContext, Trigger, View};
pub(crate) use press::Deadline;

#[cfg(test)]
mod cloud_tests;
#[cfg(test)]
mod tests;
