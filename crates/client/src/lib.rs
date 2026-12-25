//! Matrix client without a user interface. The firmware and the tests on the PC
//! use the same code; they bring their own flash and HTTP.

pub mod api;
pub mod client;
pub mod media;
mod pack;
#[cfg(feature = "pc")]
pub mod pc;
pub mod room;
pub mod signal;
pub mod store;
pub mod trust;
